use std::future::Future;
use std::time::Duration;

use crate::response::RequestFailure;
use aws_sdk_athena::Client;
use aws_sdk_athena::config::timeout::TimeoutConfig;
use aws_sdk_athena::error::ProvideErrorMetadata;
use aws_sdk_athena::operation::get_query_execution::GetQueryExecutionOutput;
use aws_sdk_athena::types::{
    EncryptionOption, QueryExecutionContext, QueryExecutionState, ResultConfiguration, WorkGroup,
    WorkGroupState,
};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use uuid::Uuid;

use crate::{Connection, Error, QueryCancellation};

mod submission;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Limits apply to the query lifecycle. A stop request gets up to five additional
/// seconds. Submission has a ten-second network bound; interactive sign-in may
/// take longer, within the query deadline, and can be cancelled before sending.
#[derive(Clone, Debug)]
pub struct QueryOptions {
    pub timeout: Duration,
    pub poll_interval: Duration,
    /// Positional Athena parameter expressions, kept separate from the SQL.
    pub execution_parameters: Vec<String>,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30 * 60),
            poll_interval: Duration::from_secs(1),
            execution_parameters: Vec::new(),
        }
    }
}

impl QueryOptions {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.timeout.is_zero()
            || self.timeout > Duration::from_secs(86400)
            || self.poll_interval.is_zero()
            || self.poll_interval > Duration::from_secs(60)
        {
            return Err(Error::InvalidSetting("query timeout or poll interval"));
        }
        Ok(())
    }
}

/// Why the client stopped waiting. This retains the original failure even when
/// Athena cannot be reached to stop the remote execution.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueryInterruption {
    #[error("cancelled")]
    Cancelled,
    #[error("deadline exceeded")]
    TimedOut,
    #[error("AWS {operation} failed ({code}){detail}", detail = crate::error::message_suffix(.message))]
    RequestFailed {
        operation: &'static str,
        code: String,
        message: Option<String>,
        response: RequestFailure,
    },
    #[error("AWS returned an invalid {0}")]
    InvalidResponse(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CancellationStatus {
    #[error("not submitted")]
    NotSubmitted,
    /// Athena accepted StopQueryExecution, or already reported CANCELLED.
    #[error("requested")]
    Requested,
    /// Credentials expired, the stop request failed, or its deadline elapsed.
    #[error("unconfirmed; the remote query may still be running")]
    Unconfirmed,
}

/// A completed UNLOAD, before downloading or decoding any result rows.
/// This low-level operation does not promise global row ordering across files.
#[derive(Clone)]
pub struct QueryExecution {
    pub response: Box<GetQueryExecutionOutput>,
    pub query_id: String,
    pub manifest_location: Option<String>,
    pub data_prefix: String,
    pub result_configuration: ResultConfiguration,
}

impl std::fmt::Debug for QueryExecution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryExecution")
            .field("query_id", &self.query_id)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Submit the supplied SQL inside Parquet UNLOAD and await its completion.
    /// Athena validates the enclosed query.
    /// Output goes under a fresh prefix in the workgroup's configured result
    /// location. No bucket listing or deletion is performed.
    ///
    /// Keep awaiting this future after signalling cancellation. Once submission
    /// reaches the network, the client waits for its query ID (at most ten seconds),
    /// then requests a stop. Dropping the future cannot guarantee remote cancellation.
    pub async fn execute_unload(
        &self,
        sql: &str,
        options: &QueryOptions,
        cancellation: &QueryCancellation,
    ) -> Result<QueryExecution, Error> {
        let query = query_text(sql)?;
        options.validate()?;
        self.execute_sql_unload(
            query.to_owned(),
            options,
            cancellation,
            Instant::now() + options.timeout,
        )
        .await
    }

    pub(crate) async fn execute_sql_unload(
        &self,
        query: String,
        options: &QueryOptions,
        cancellation: &QueryCancellation,
        deadline: Instant,
    ) -> Result<QueryExecution, Error> {
        options.validate()?;
        let guard = RequestGuard {
            connection: self,
            cancellation,
            deadline,
        };
        let client = Client::from_conf(
            aws_sdk_athena::config::Builder::from(self.aws_config())
                .timeout_config(
                    TimeoutConfig::builder()
                        .operation_timeout(guard.request_timeout(REQUEST_TIMEOUT))
                        .build(),
                )
                .build(),
        );
        let workgroup = guard
            .run(async {
                client
                    .get_work_group()
                    .work_group(&self.options().workgroup)
                    .send()
                    .await
                    .map_err(|error| QueryInterruption::RequestFailed {
                        operation: "GetWorkGroup",
                        code: error
                            .as_service_error()
                            .and_then(|error| error.code())
                            .unwrap_or("request failed")
                            .to_owned(),
                        message: crate::error::service_message(error.as_service_error()),
                        response: RequestFailure::new(error),
                    })
            })
            .await
            .map_err(before_submission)?;
        let request_token = Uuid::new_v4().to_string();
        let destination = QueryDestination::new(
            workgroup.work_group(),
            self.options().output_location.as_deref(),
            &request_token,
        )?;
        let unload = format!(
            "UNLOAD (\n{query}\n) TO '{}' WITH (format = 'PARQUET', compression = 'SNAPPY')",
            destination.data_prefix.replace('\'', "''")
        );
        guard.check().map_err(before_submission)?;
        let query_id = self
            .submit_unload(
                &client,
                unload,
                options,
                &destination,
                &request_token,
                &guard,
            )
            .await?;
        let result = self
            .poll_query(&client, &query_id, &destination, &guard, options)
            .await;
        match result {
            Ok(result) => Ok(result),
            Err(PollError::Failed(response)) => Err(Error::QueryFailed { query_id, response }),
            Err(PollError::Cancelled(response)) => Err(Error::QueryInterrupted {
                response: Some(response),
                query_id: Some(query_id),
                reason: QueryInterruption::Cancelled,
                cancellation: CancellationStatus::Requested,
            }),
            Err(PollError::Interrupted { reason, response }) => {
                let cancellation = self.stop_query(&client, &query_id).await;
                Err(Error::QueryInterrupted {
                    response,
                    query_id: Some(query_id),
                    reason,
                    cancellation,
                })
            }
        }
    }

    async fn submit_unload(
        &self,
        client: &Client,
        unload: String,
        options: &QueryOptions,
        destination: &QueryDestination,
        request_token: &str,
        guard: &RequestGuard<'_>,
    ) -> Result<String, Error> {
        let submission = submission::Submission::default();
        let started = client
            .start_query_execution()
            .client_request_token(request_token)
            .query_string(unload)
            .set_execution_parameters(
                (!options.execution_parameters.is_empty())
                    .then(|| options.execution_parameters.clone()),
            )
            .work_group(&self.options().workgroup)
            .query_execution_context(
                QueryExecutionContext::builder()
                    .catalog("AwsDataCatalog")
                    .database(&self.options().schema)
                    .build(),
            )
            .result_configuration(destination.configuration.clone())
            .customize()
            .interceptor(submission.clone())
            .send();
        let started = submission
            .wait(
                async {
                    started.await.map_err(|error| Error::QuerySubmission {
                        outcome_unknown: submission.sent() && error.as_service_error().is_none(),
                        code: error
                            .as_service_error()
                            .and_then(|error| error.code())
                            .unwrap_or(if submission.sent() {
                                "request failed; submission outcome unknown"
                            } else {
                                "request failed before submission"
                            })
                            .to_owned(),
                        message: crate::error::service_message(error.as_service_error()),
                        response: Some(RequestFailure::new(error)),
                        request_token: request_token.to_owned(),
                    })
                },
                guard,
                request_token,
            )
            .await?;
        if let Some(id) = started.query_execution_id().filter(|id| !id.is_empty()) {
            return Ok(id.to_owned());
        }
        Err(Error::QuerySubmission {
            outcome_unknown: true,
            response: Some(RequestFailure::new(started)),
            code: "missing query ID; submission outcome unknown".to_owned(),
            message: None,
            request_token: request_token.to_owned(),
        })
    }

    async fn poll_query(
        &self,
        client: &Client,
        query_id: &str,
        destination: &QueryDestination,
        guard: &RequestGuard<'_>,
        options: &QueryOptions,
    ) -> Result<QueryExecution, PollError> {
        loop {
            let response = guard
                .run(async {
                    client
                        .get_query_execution()
                        .query_execution_id(query_id)
                        .send()
                        .await
                        .map_err(|error| QueryInterruption::RequestFailed {
                            operation: "GetQueryExecution",
                            code: error
                                .as_service_error()
                                .and_then(|error| error.code())
                                .unwrap_or("request failed")
                                .to_owned(),
                            message: crate::error::service_message(error.as_service_error()),
                            response: RequestFailure::new(error),
                        })
                })
                .await?;
            let execution = response
                .query_execution()
                .ok_or(QueryInterruption::InvalidResponse("query execution"))?;
            if execution.query_execution_id() != Some(query_id)
                || execution.work_group() != Some(self.options().workgroup.as_str())
            {
                return Err(QueryInterruption::InvalidResponse("query identity").into());
            }
            match execution.status().and_then(|status| status.state()) {
                Some(QueryExecutionState::Succeeded) => {
                    let (manifest_location, result_configuration) =
                        match destination.validate(execution) {
                            Ok(locations) => locations,
                            Err(reason) => return Err(PollError::rejected(reason, response)),
                        };
                    return Ok(QueryExecution {
                        query_id: query_id.to_owned(),
                        manifest_location,
                        data_prefix: destination.data_prefix.clone(),
                        result_configuration,
                        response: Box::new(response),
                    });
                }
                Some(QueryExecutionState::Failed) => {
                    return Err(PollError::Failed(Box::new(response)));
                }
                Some(QueryExecutionState::Cancelled) => {
                    return Err(PollError::Cancelled(Box::new(response)));
                }
                Some(QueryExecutionState::Queued | QueryExecutionState::Running) => {}
                _ => {
                    let field = if execution.status().is_none() {
                        "query status"
                    } else {
                        "query state"
                    };
                    return Err(PollError::rejected(
                        QueryInterruption::InvalidResponse(field),
                        response,
                    ));
                }
            }
            guard
                .run(async {
                    sleep(options.poll_interval).await;
                    Ok(())
                })
                .await?;
        }
    }

    async fn stop_query(&self, client: &Client, query_id: &str) -> CancellationStatus {
        match timeout(
            STOP_TIMEOUT,
            client
                .stop_query_execution()
                .query_execution_id(query_id)
                .send(),
        )
        .await
        {
            Ok(Ok(_)) => CancellationStatus::Requested,
            _ => CancellationStatus::Unconfirmed,
        }
    }
}

struct QueryDestination {
    data_prefix: String,
    output_prefix: String,
    configuration: ResultConfiguration,
}

impl QueryDestination {
    fn new(
        workgroup: Option<&WorkGroup>,
        output_location: Option<&str>,
        request_token: &str,
    ) -> Result<Self, Error> {
        let workgroup = workgroup.ok_or(Error::InvalidServiceResponse("GetWorkGroup"))?;
        if workgroup.state() != Some(&WorkGroupState::Enabled) {
            return Err(Error::InvalidSetting("workgroup must be enabled"));
        }
        let settings = workgroup
            .configuration()
            .ok_or(Error::InvalidSetting("workgroup result configuration"))?;
        let output_location =
            output_location.filter(|_| settings.enforce_work_group_configuration() != Some(true));
        let mut configuration = match settings.result_configuration() {
            Some(configuration) => configuration.clone(),
            None if output_location.is_some() => ResultConfiguration::builder().build(),
            None => return Err(Error::InvalidSetting("workgroup result configuration")),
        };
        if let Some(location) = output_location {
            configuration.output_location = Some(location.to_owned());
        }
        let output_prefix = configuration
            .output_location()
            .and_then(crate::location::S3Location::prefix)
            .ok_or(Error::InvalidSetting("workgroup output location"))?;
        if let Some(encryption) = configuration.encryption_configuration() {
            if !matches!(
                encryption.encryption_option(),
                EncryptionOption::SseS3 | EncryptionOption::SseKms
            ) {
                return Err(Error::InvalidSetting(
                    "workgroup encryption must use server-side encryption",
                ));
            }
            if encryption.encryption_option() == &EncryptionOption::SseKms
                && encryption
                    .kms_key()
                    .is_none_or(|key| !crate::result::transport::valid_kms_key(key))
            {
                return Err(Error::InvalidSetting(
                    "workgroup KMS key must be a key ARN or UUID",
                ));
            }
        }
        Ok(Self {
            data_prefix: format!("{output_prefix}ckdata/{request_token}/"),
            output_prefix,
            configuration,
        })
    }

    fn validate(
        &self,
        execution: &aws_sdk_athena::types::QueryExecution,
    ) -> Result<(Option<String>, ResultConfiguration), QueryInterruption> {
        let manifest_location = execution
            .statistics()
            .and_then(|stats| stats.data_manifest_location())
            .filter(|location| !location.is_empty())
            .map(|location| {
                if self.contains_output(location) {
                    Ok(location.to_owned())
                } else {
                    Err(QueryInterruption::InvalidResponse("manifest location"))
                }
            })
            .transpose()?;
        let configuration = execution
            .result_configuration()
            .filter(|actual| {
                actual.encryption_configuration() == self.configuration.encryption_configuration()
                    && actual.expected_bucket_owner() == self.configuration.expected_bucket_owner()
                    && actual
                        .output_location()
                        .is_some_and(|location| self.contains_output(location))
            })
            .ok_or(QueryInterruption::InvalidResponse(
                "query result configuration",
            ))?;
        Ok((manifest_location, configuration.clone()))
    }

    fn contains_output(&self, location: &str) -> bool {
        location.starts_with(&self.output_prefix) && s3_location(location)
    }
}

pub(crate) struct RequestGuard<'a> {
    pub(crate) connection: &'a Connection,
    pub(crate) cancellation: &'a QueryCancellation,
    pub(crate) deadline: Instant,
}

impl RequestGuard<'_> {
    pub(crate) fn request_timeout(&self, normal: Duration) -> Duration {
        self.connection
            .request_timeout(normal)
            .min(self.deadline.saturating_duration_since(Instant::now()))
    }
    pub(crate) fn check(&self) -> Result<(), QueryInterruption> {
        if self.cancellation.is_cancelled() {
            return Err(QueryInterruption::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(QueryInterruption::TimedOut);
        }
        Ok(())
    }

    pub(crate) async fn run<T>(
        &self,
        request: impl Future<Output = Result<T, QueryInterruption>>,
    ) -> Result<T, QueryInterruption> {
        self.check()?;
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(QueryInterruption::Cancelled),
            _ = sleep_until(self.deadline) => Err(QueryInterruption::TimedOut),
            result = request => result,
        }
    }
}

fn before_submission(reason: QueryInterruption) -> Error {
    Error::QueryInterrupted {
        response: None,
        query_id: None,
        reason,
        cancellation: CancellationStatus::NotSubmitted,
    }
}

enum PollError {
    Interrupted {
        reason: QueryInterruption,
        response: Option<Box<GetQueryExecutionOutput>>,
    },
    Failed(Box<GetQueryExecutionOutput>),
    Cancelled(Box<GetQueryExecutionOutput>),
}

impl PollError {
    fn rejected(reason: QueryInterruption, response: GetQueryExecutionOutput) -> Self {
        Self::Interrupted {
            reason,
            response: Some(Box::new(response)),
        }
    }
}

impl From<QueryInterruption> for PollError {
    fn from(reason: QueryInterruption) -> Self {
        Self::Interrupted {
            reason,
            response: None,
        }
    }
}

pub(crate) fn query_text(sql: &str) -> Result<&str, Error> {
    // Remove only surrounding whitespace and one terminal delimiter. The SQL
    // body, including comments and dialect-specific syntax, belongs to Athena.
    let query = sql
        .trim()
        .strip_suffix(';')
        .unwrap_or(sql.trim())
        .trim_end();
    if query.is_empty() {
        Err(Error::InvalidQuery("provide a query"))
    } else {
        Ok(query)
    }
}

fn s3_location(location: &str) -> bool {
    crate::location::S3Location::parse(location).is_some()
}

#[cfg(test)]
mod tests;
