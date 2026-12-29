use super::*;
use aws_config::BehaviorVersion;
use aws_config::retry::RetryConfig;
use aws_credential_types::Credentials;
use aws_credential_types::provider::SharedCredentialsProvider;
use aws_sdk_athena::types::QueryExecution as AthenaQueryExecution;
use aws_sdk_athena::types::{
    EncryptionConfiguration, QueryExecutionStatistics, WorkGroupConfiguration,
};
use aws_smithy_async::time::StaticTimeSource;
use aws_smithy_http_client::test_util::{
    NeverClient, ReplayEvent, StaticReplayClient, infallible_client_fn,
};
use aws_smithy_types::body::SdkBody;
use aws_types::{SdkConfig, region::Region};
use serde_json::{Value, json};

use crate::ConnectionOptions;

const OUTPUT: &str = "s3://synthetic-results/results/reader/";
const QUERY_ID: &str = "synthetic-query";

fn configuration() -> Value {
    json!({"OutputLocation": OUTPUT, "EncryptionConfiguration": {"EncryptionOption": "SSE_S3"}, "ExpectedBucketOwner": "000000000000"})
}

fn workgroup() -> Value {
    json!({"WorkGroup": {"Name": "synthetic", "State": "ENABLED", "Configuration": {"ResultConfiguration": configuration()}}})
}

fn execution(state: &str) -> Value {
    let mut config = configuration();
    config["OutputLocation"] = json!(format!("{OUTPUT}{QUERY_ID}.txt"));
    json!({"QueryExecution": {"QueryExecutionId": QUERY_ID, "WorkGroup": "synthetic", "Status": {"State": state, "StateChangeReason": "synthetic failure reason"}, "Statistics": {"DataManifestLocation": format!("{OUTPUT}{QUERY_ID}-manifest.csv")}, "ResultConfiguration": config}})
}

fn config() -> aws_types::sdk_config::Builder {
    SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-west-2"))
        .credentials_provider(SharedCredentialsProvider::new(Credentials::new(
            "SYNTHETIC",
            "synthetic-secret",
            None,
            None,
            "synthetic-test",
        )))
        .time_source(StaticTimeSource::from_secs(1_704_067_200))
        .retry_config(RetryConfig::standard().with_max_attempts(1))
}

fn replay(responses: Vec<(u16, Value)>) -> StaticReplayClient {
    StaticReplayClient::new(
        responses
            .into_iter()
            .map(|(status, body)| {
                ReplayEvent::new(
                    http::Request::new(SdkBody::empty()),
                    http::Response::builder()
                        .status(status)
                        .header("content-type", "application/x-amz-json-1.1")
                        .header("x-amzn-requestid", "synthetic-id")
                        .body(SdkBody::from(body.to_string()))
                        .unwrap(),
                )
            })
            .collect(),
    )
}

async fn connection(http: StaticReplayClient) -> Connection {
    Connection::from_config(
        ConnectionOptions::new("synthetic", "synthetic_schema"),
        config().http_client(http).build(),
    )
    .await
    .unwrap()
}

fn requests(http: &StaticReplayClient) -> Vec<(String, Value)> {
    http.actual_requests()
        .map(|request| {
            (
                request
                    .headers()
                    .get("x-amz-target")
                    .unwrap()
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .to_owned(),
                serde_json::from_slice(request.body().bytes().unwrap()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn query_text_preserves_sql_and_only_removes_a_terminal_delimiter() {
    for sql in [
        "SELECT '; DELETE FROM fake' AS \"odd; name\" ORDER BY 1",
        "WITH t AS (SELECT 1 AS x) SELECT x FROM t",
        "SELECT * FROM (SELECT 1 AS x ORDER BY x) t ORDER BY x DESC",
        "SELECT CAST(1 AS BIGINT) -- a trailing comment",
    ] {
        assert_eq!(query_text(sql).unwrap(), sql);
    }
    assert_eq!(query_text("  SELECT 1;  ").unwrap(), "SELECT 1");
    for sql in ["", "  ", ";"] {
        assert!(matches!(query_text(sql), Err(Error::InvalidQuery(_))));
    }
}

fn destination_configuration() -> ResultConfiguration {
    ResultConfiguration::builder()
        .output_location(OUTPUT)
        .encryption_configuration(
            EncryptionConfiguration::builder()
                .encryption_option(EncryptionOption::SseS3)
                .build()
                .unwrap(),
        )
        .expected_bucket_owner("000000000000")
        .build()
}

fn destination_workgroup(configuration: Option<ResultConfiguration>) -> WorkGroup {
    WorkGroup::builder()
        .name("synthetic")
        .state(WorkGroupState::Enabled)
        .configuration(
            WorkGroupConfiguration::builder()
                .set_result_configuration(configuration)
                .build(),
        )
        .build()
        .unwrap()
}

#[test]
fn client_output_location_respects_workgroup_enforcement_and_keeps_protection_settings() {
    let override_location = "s3://synthetic-client-results/custom/";
    for enforced in [false, true] {
        let configuration = destination_configuration();
        let mut workgroup = destination_workgroup(Some(configuration.clone()));
        workgroup
            .configuration
            .as_mut()
            .unwrap()
            .enforce_work_group_configuration = Some(enforced);
        let destination =
            QueryDestination::new(Some(&workgroup), Some(override_location), "token").unwrap();
        let expected = if enforced {
            configuration.output_location().unwrap()
        } else {
            override_location
        };
        assert_eq!(destination.configuration.output_location(), Some(expected));
        assert_eq!(destination.data_prefix, format!("{expected}ckdata/token/"));
        assert_eq!(
            destination.configuration.encryption_configuration(),
            configuration.encryption_configuration()
        );
        assert_eq!(
            destination.configuration.expected_bucket_owner(),
            configuration.expected_bucket_owner()
        );
        assert_eq!(
            workgroup.configuration().unwrap().result_configuration(),
            Some(&configuration)
        );
    }
}

#[test]
fn client_output_location_supplies_a_missing_location_unless_the_workgroup_enforces_settings() {
    for has_configuration in [false, true] {
        let mut workgroup = destination_workgroup(
            has_configuration.then(|| ResultConfiguration::builder().build()),
        );
        let destination = QueryDestination::new(
            Some(&workgroup),
            Some("s3://synthetic-client-results"),
            "token",
        )
        .unwrap();
        assert_eq!(
            destination.data_prefix,
            "s3://synthetic-client-results/ckdata/token/"
        );
        workgroup
            .configuration
            .as_mut()
            .unwrap()
            .enforce_work_group_configuration = Some(true);
        assert!(matches!(
            QueryDestination::new(
                Some(&workgroup),
                Some("s3://synthetic-client-results"),
                "token"
            ),
            Err(Error::InvalidSetting(_))
        ));
    }
}

#[test]
fn destination_requires_an_enabled_workgroup_and_valid_output_settings() {
    assert!(matches!(
        QueryDestination::new(None, None, "token"),
        Err(Error::InvalidServiceResponse("GetWorkGroup"))
    ));
    let mut workgroup = destination_workgroup(Some(destination_configuration()));
    for state in [None, Some(WorkGroupState::Disabled)] {
        workgroup.state = state;
        assert!(matches!(
            QueryDestination::new(Some(&workgroup), None, "token"),
            Err(Error::InvalidSetting("workgroup must be enabled"))
        ));
    }
    let mut workgroup = destination_workgroup(None);
    for configuration in [workgroup.configuration.take(), None] {
        workgroup.configuration = configuration;
        assert!(matches!(
            QueryDestination::new(Some(&workgroup), None, "token"),
            Err(Error::InvalidSetting("workgroup result configuration"))
        ));
    }
    for output in [
        None,
        Some(""),
        Some("s3://synthetic-results/path/../other/"),
    ] {
        let configuration = ResultConfiguration::builder()
            .set_output_location(output.map(str::to_owned))
            .build();
        let workgroup = destination_workgroup(Some(configuration));
        assert!(matches!(
            QueryDestination::new(Some(&workgroup), None, "token"),
            Err(Error::InvalidSetting("workgroup output location"))
        ));
    }
    for (output, prefix) in [
        (
            "s3://synthetic-results/path",
            "s3://synthetic-results/path/",
        ),
        (
            "s3://synthetic-results/path//",
            "s3://synthetic-results/path//",
        ),
    ] {
        let configuration = ResultConfiguration::builder()
            .output_location(output)
            .build();
        let workgroup = destination_workgroup(Some(configuration.clone()));
        let destination = QueryDestination::new(Some(&workgroup), None, "token").unwrap();
        assert_eq!(destination.data_prefix, format!("{prefix}ckdata/token/"));
        assert_eq!(destination.configuration.output_location(), Some(output));
    }
}

#[test]
fn destination_accepts_only_verifiable_server_side_encryption() {
    for (option, key, expected_error) in [
        (EncryptionOption::SseS3, None, None),
        (
            EncryptionOption::SseKms,
            Some("12345678-1234-1234-1234-123456789abc"),
            None,
        ),
        (
            EncryptionOption::CseKms,
            None,
            Some("workgroup encryption must use server-side encryption"),
        ),
        (
            EncryptionOption::SseKms,
            None,
            Some("workgroup KMS key must be a key ARN or UUID"),
        ),
        (
            EncryptionOption::SseKms,
            Some("alias/synthetic"),
            Some("workgroup KMS key must be a key ARN or UUID"),
        ),
    ] {
        let mut configuration = destination_configuration();
        configuration.encryption_configuration = Some(
            EncryptionConfiguration::builder()
                .encryption_option(option)
                .set_kms_key(key.map(str::to_owned))
                .build()
                .unwrap(),
        );
        let workgroup = destination_workgroup(Some(configuration));
        match expected_error {
            Some(expected) => assert!(matches!(
                QueryDestination::new(Some(&workgroup), None, "token"),
                Err(Error::InvalidSetting(actual)) if actual == expected
            )),
            None => assert!(QueryDestination::new(Some(&workgroup), None, "token").is_ok()),
        }
    }
}

#[test]
fn destination_allows_an_absent_or_empty_manifest_but_requires_actual_result_output() {
    let configuration = destination_configuration();
    let workgroup = destination_workgroup(Some(configuration.clone()));
    let destination = QueryDestination::new(Some(&workgroup), None, "token").unwrap();
    for statistics in [
        None,
        Some(QueryExecutionStatistics::builder().build()),
        Some(
            QueryExecutionStatistics::builder()
                .data_manifest_location("")
                .build(),
        ),
    ] {
        let execution = AthenaQueryExecution::builder()
            .result_configuration(configuration.clone())
            .set_statistics(statistics)
            .build();
        let (manifest, _) = destination.validate(&execution).unwrap();
        assert_eq!(manifest, None);
        assert_eq!(destination.data_prefix, format!("{OUTPUT}ckdata/token/"));
    }
    let mut missing_output = configuration.clone();
    missing_output.output_location = None;
    let mut empty_output = configuration;
    empty_output.output_location = Some(String::new());
    for actual in [None, Some(missing_output), Some(empty_output)] {
        let execution = AthenaQueryExecution::builder()
            .set_result_configuration(actual)
            .build();
        assert!(matches!(
            destination.validate(&execution),
            Err(QueryInterruption::InvalidResponse(
                "query result configuration"
            ))
        ));
    }
}

#[test]
fn destination_uses_the_same_output_boundary_for_manifest_and_result_locations() {
    let configuration = destination_configuration();
    let workgroup = destination_workgroup(Some(configuration.clone()));
    let destination = QueryDestination::new(Some(&workgroup), None, "token").unwrap();
    for (location, valid) in [
        (format!("{OUTPUT}query.txt"), true),
        (format!("{OUTPUT}nested/query.txt"), true),
        (
            "s3://synthetic-results/results/readers/query.txt".into(),
            false,
        ),
        (
            "s3://other-synthetic/results/reader/query.txt".into(),
            false,
        ),
        (format!("{OUTPUT}../query.txt"), false),
        (format!("{OUTPUT}%2e%2e/query.txt"), false),
        (format!("{OUTPUT}query.txt?query"), false),
        (format!("{OUTPUT}query.txt\n"), false),
        ("https://synthetic/results/reader/query.txt".into(), false),
    ] {
        let execution = AthenaQueryExecution::builder()
            .result_configuration(configuration.clone())
            .statistics(
                QueryExecutionStatistics::builder()
                    .data_manifest_location(&location)
                    .build(),
            )
            .build();
        let result = destination.validate(&execution);
        assert_eq!(result.is_ok(), valid, "manifest {location:?}");
        if !valid {
            assert!(matches!(
                result,
                Err(QueryInterruption::InvalidResponse("manifest location"))
            ));
        }
        let mut actual = configuration.clone();
        actual.output_location = Some(location.clone());
        let execution = AthenaQueryExecution::builder()
            .result_configuration(actual)
            .build();
        let result = destination.validate(&execution);
        assert_eq!(result.is_ok(), valid, "result {location:?}");
        if !valid {
            assert!(matches!(
                result,
                Err(QueryInterruption::InvalidResponse(
                    "query result configuration"
                ))
            ));
        }
    }
}

#[test]
fn destination_requires_matching_encryption_and_bucket_owner() {
    let configuration = destination_configuration();
    let workgroup = destination_workgroup(Some(configuration.clone()));
    let destination = QueryDestination::new(Some(&workgroup), None, "token").unwrap();
    let mut no_encryption = configuration.clone();
    no_encryption.encryption_configuration = None;
    let mut different_encryption = configuration.clone();
    different_encryption.encryption_configuration = Some(
        EncryptionConfiguration::builder()
            .encryption_option(EncryptionOption::SseKms)
            .kms_key("12345678-1234-1234-1234-123456789abc")
            .build()
            .unwrap(),
    );
    let mut no_owner = configuration.clone();
    no_owner.expected_bucket_owner = None;
    let mut different_owner = configuration;
    different_owner.expected_bucket_owner = Some("111111111111".into());
    for actual in [
        no_encryption,
        different_encryption,
        no_owner,
        different_owner,
    ] {
        let execution = AthenaQueryExecution::builder()
            .result_configuration(actual)
            .build();
        assert!(matches!(
            destination.validate(&execution),
            Err(QueryInterruption::InvalidResponse(
                "query result configuration"
            ))
        ));
    }
}

#[tokio::test]
async fn invalid_sql_options_and_pre_cancelled_queries_make_no_requests() {
    let connection = Connection::from_config(
        ConnectionOptions::new("synthetic", "schema"),
        config().http_client(NeverClient::new()).build(),
    )
    .await
    .unwrap();
    let token = QueryCancellation::new();
    assert!(matches!(
        connection
            .execute_unload("  ; ", &QueryOptions::default(), &token)
            .await,
        Err(Error::InvalidQuery(_))
    ));
    let invalid = QueryOptions {
        timeout: Duration::ZERO,
        ..QueryOptions::default()
    };
    assert!(matches!(
        connection
            .execute_unload("SELECT 1", &invalid, &token)
            .await,
        Err(Error::InvalidSetting(_))
    ));
    token.cancel();
    assert!(matches!(
        connection
            .execute_unload("SELECT 1", &QueryOptions::default(), &token)
            .await,
        Err(Error::QueryInterrupted {
            query_id: None,
            reason: QueryInterruption::Cancelled,
            cancellation: CancellationStatus::NotSubmitted,
            ..
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn unload_forwards_client_output_only_when_the_workgroup_allows_it() {
    const CLIENT_OUTPUT: &str = "s3://synthetic-client-results/custom/";
    for enforced in [false, true] {
        let output = if enforced { OUTPUT } else { CLIENT_OUTPUT };
        let mut group = workgroup();
        group["WorkGroup"]["Configuration"]["EnforceWorkGroupConfiguration"] = json!(enforced);
        let mut completed = execution("SUCCEEDED");
        completed["QueryExecution"]["ResultConfiguration"]["OutputLocation"] =
            json!(format!("{output}{QUERY_ID}.txt"));
        completed["QueryExecution"]["Statistics"]["DataManifestLocation"] =
            json!(format!("{output}{QUERY_ID}-manifest.csv"));
        let http = replay(vec![
            (200, group),
            (200, json!({"QueryExecutionId": QUERY_ID})),
            (200, completed),
        ]);
        let mut options = ConnectionOptions::new("synthetic", "synthetic_schema");
        options.output_location = Some(CLIENT_OUTPUT.to_owned());
        let connection =
            Connection::from_config(options, config().http_client(http.clone()).build())
                .await
                .unwrap();
        let execution = connection
            .execute_unload(
                "SELECT 1 AS x",
                &QueryOptions::default(),
                &QueryCancellation::new(),
            )
            .await
            .unwrap();
        let requests = requests(&http);
        let submitted = &requests[1].1;
        let mut expected = configuration();
        expected["OutputLocation"] = json!(output);
        assert_eq!(submitted["ResultConfiguration"], expected);
        assert!(
            submitted["QueryString"]
                .as_str()
                .unwrap()
                .contains(&format!("TO '{output}ckdata/"))
        );
        assert!(execution.data_prefix.starts_with(output));
    }
}

#[tokio::test(start_paused = true)]
async fn unload_uses_workgroup_settings_unique_output_and_tracks_state_regressions() {
    let mut completed = execution("SUCCEEDED");
    completed["QueryExecution"]["Query"] = json!("synthetic private SQL");
    completed["QueryExecution"]["ExecutionParameters"] = json!(["synthetic private value"]);
    let http = replay(vec![
        (200, workgroup()),
        (200, json!({"QueryExecutionId": QUERY_ID})),
        (200, execution("RUNNING")),
        (200, execution("QUEUED")),
        (200, completed),
    ]);
    let result = connection(http.clone())
        .await
        .execute_unload(
            "SELECT 1 AS x ORDER BY x DESC -- trailing",
            &QueryOptions::default(),
            &QueryCancellation::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.query_id, QUERY_ID);
    assert_eq!(
        result.response.query_execution().unwrap().query(),
        Some("synthetic private SQL")
    );
    assert!(!format!("{result:?}").contains("synthetic private"));
    assert_eq!(
        result.manifest_location,
        Some(format!("{OUTPUT}{QUERY_ID}-manifest.csv"))
    );
    let requests = requests(&http);
    assert_eq!(
        requests
            .iter()
            .map(|(target, _)| target.as_str())
            .collect::<Vec<_>>(),
        [
            "GetWorkGroup",
            "StartQueryExecution",
            "GetQueryExecution",
            "GetQueryExecution",
            "GetQueryExecution"
        ]
    );
    let start = &requests[1].1;
    assert_eq!(start["WorkGroup"], "synthetic");
    assert_eq!(
        start["QueryExecutionContext"],
        json!({"Catalog": "AwsDataCatalog", "Database": "synthetic_schema"})
    );
    assert_eq!(start["ResultConfiguration"], configuration());
    let token = start["ClientRequestToken"].as_str().unwrap();
    assert!(Uuid::parse_str(token).is_ok());
    assert_eq!(result.data_prefix, format!("{OUTPUT}ckdata/{token}/"));
    assert_eq!(
        start["QueryString"],
        format!(
            "UNLOAD (\nSELECT 1 AS x ORDER BY x DESC -- trailing\n) TO '{}' WITH (format = 'PARQUET', compression = 'SNAPPY')",
            result.data_prefix
        )
    );
}

async fn failed_query(status: Value) -> Error {
    let mut response = execution("FAILED");
    response["QueryExecution"]["Query"] = json!("synthetic private SQL");
    response["QueryExecution"]["ExecutionParameters"] = json!(["synthetic private value"]);
    response["QueryExecution"]["Status"] = status;
    let http = replay(vec![
        (200, workgroup()),
        (200, json!({"QueryExecutionId": QUERY_ID})),
        (200, response),
    ]);
    let error = connection(http.clone())
        .await
        .execute_unload(
            "SELECT 1",
            &QueryOptions::default(),
            &QueryCancellation::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(requests(&http).len(), 3);
    error
}

#[tokio::test]
async fn athena_failure_preserves_classification_independently_of_the_reason() {
    for (retryable, supplied_reason) in [(false, "first detail"), (true, "different detail")] {
        let error = failed_query(json!({
            "State": "FAILED",
            "StateChangeReason": supplied_reason,
            "AthenaError": {"ErrorCategory": 2, "ErrorType": 1500, "ErrorMessage":"separate detail", "Retryable": retryable}
        }))
        .await;
        let (id, response) = error.query_failure().unwrap();
        assert_eq!(
            response.query_execution().unwrap().execution_parameters(),
            ["synthetic private value"]
        );
        assert!(!format!("{error:?}").contains("synthetic private"));
        let status = response.query_execution().unwrap().status().unwrap();
        let data = crate::response::athena_output(response).unwrap();
        assert_eq!(
            data.as_object().unwrap()["ResponseMetadata"]
                .as_object()
                .unwrap()["RequestId"]
                .as_string(),
            Some("synthetic-id")
        );
        assert_eq!(id, QUERY_ID);
        let details = status.athena_error().unwrap();
        assert_eq!(details.error_category, Some(2));
        assert_eq!(details.error_type, Some(1500));
        assert_eq!(details.retryable(), retryable);
        assert_eq!(details.error_message(), Some("separate detail"));
        assert_eq!(status.state_change_reason(), Some(supplied_reason));
        assert_eq!(error.cancellation_status(), None);
    }
}

#[tokio::test]
async fn failure_without_classification_leaves_missing_fields_unknown() {
    let error = failed_query(json!({
        "State": "FAILED",
        "StateChangeReason": "AccessDenied"
    }))
    .await;
    let (id, response) = error.query_failure().unwrap();
    let status = response.query_execution().unwrap().status().unwrap();
    assert_eq!(id, QUERY_ID);
    assert!(status.athena_error().is_none());
}

#[tokio::test]
async fn remote_cancelled_is_terminal_and_does_not_issue_another_stop() {
    let http = replay(vec![
        (200, workgroup()),
        (200, json!({"QueryExecutionId": QUERY_ID})),
        (200, execution("CANCELLED")),
    ]);
    let error = connection(http.clone())
        .await
        .execute_unload(
            "SELECT 1",
            &QueryOptions::default(),
            &QueryCancellation::new(),
        )
        .await
        .unwrap_err();
    let detail = error.binding_response().unwrap().unwrap();
    let execution = detail.as_object().unwrap()["QueryExecution"]
        .as_object()
        .unwrap();
    assert_eq!(execution["QueryExecutionId"].as_string(), Some(QUERY_ID));
    assert!(
        matches!(error, Error::QueryInterrupted { query_id: Some(id), reason: QueryInterruption::Cancelled, cancellation: CancellationStatus::Requested, .. } if id == QUERY_ID)
    );
    assert_eq!(requests(&http).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn deadline_stops_the_submitted_query_and_preserves_timeout_if_stop_fails() {
    for stop_status in [200, 403] {
        let http = replay(vec![
            (200, workgroup()),
            (200, json!({"QueryExecutionId": QUERY_ID})),
            (200, execution("RUNNING")),
            (
                stop_status,
                json!({"__type": "AccessDeniedException", "Message": "synthetic response detail"}),
            ),
        ]);
        let options = QueryOptions {
            timeout: Duration::from_secs(2),
            poll_interval: Duration::from_secs(10),
            ..QueryOptions::default()
        };
        let error = connection(http.clone())
            .await
            .execute_unload("SELECT 1", &options, &QueryCancellation::new())
            .await
            .unwrap_err();
        let expected = if stop_status == 200 {
            CancellationStatus::Requested
        } else {
            CancellationStatus::Unconfirmed
        };
        assert!(
            matches!(error, Error::QueryInterrupted { query_id: Some(id), reason: QueryInterruption::TimedOut, cancellation, .. } if id == QUERY_ID && cancellation == expected)
        );
        assert_eq!(
            requests(&http).last().unwrap(),
            &(
                "StopQueryExecution".into(),
                json!({"QueryExecutionId": QUERY_ID})
            )
        );
    }
}

#[tokio::test]
async fn cancellation_during_submission_waits_for_query_id_then_stops() {
    let token = QueryCancellation::new();
    let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls = observed.clone();
    let cancel = token.clone();
    let http = infallible_client_fn(move |request| {
        let target = request.headers()["x-amz-target"]
            .to_str()
            .unwrap()
            .rsplit('.')
            .next()
            .unwrap()
            .to_owned();
        calls.lock().unwrap().push(target.clone());
        let body = match target.as_str() {
            "GetWorkGroup" => workgroup(),
            "StartQueryExecution" => {
                cancel.cancel();
                json!({"QueryExecutionId": QUERY_ID})
            }
            "StopQueryExecution" => json!({}),
            other => panic!("unexpected request {other}"),
        };
        http::Response::builder()
            .status(200)
            .header("content-type", "application/x-amz-json-1.1")
            .body(body.to_string())
            .unwrap()
    });
    let connection = Connection::from_config(
        ConnectionOptions::new("synthetic", "schema"),
        config().http_client(http).build(),
    )
    .await
    .unwrap();
    let error = connection
        .execute_unload("SELECT 1", &QueryOptions::default(), &token)
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::QueryInterrupted { query_id: Some(id), reason: QueryInterruption::Cancelled, cancellation: CancellationStatus::Requested, .. } if id == QUERY_ID)
    );
    assert_eq!(
        *observed.lock().unwrap(),
        ["GetWorkGroup", "StartQueryExecution", "StopQueryExecution"]
    );
}

#[tokio::test(start_paused = true)]
async fn interactive_submission_preserves_network_deadline_and_cancellation_bounds() {
    for (credential_delay, deadline, cancel_after, expected_wait, transmitted) in [
        (0, 60, None, 10, true),
        (15, 60, None, 25, true),
        (15, 20, None, 20, true),
        (15, 60, Some(1), 1, false),
        (0, 60, Some(1), 10, true),
    ] {
        assert_submission_timing(
            Duration::from_secs(credential_delay),
            Duration::from_secs(deadline),
            cancel_after.map(Duration::from_secs),
            Duration::from_secs(expected_wait),
            transmitted,
        )
        .await;
    }
}

async fn assert_submission_timing(
    credential_delay: Duration,
    deadline: Duration,
    cancel_after: Option<Duration>,
    expected_wait: Duration,
    transmitted: bool,
) {
    use aws_credential_types::provider::{self, ProvideCredentials};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    #[derive(Debug)]
    struct CredentialsAfterDelay {
        delay: Duration,
        calls: AtomicUsize,
    }
    impl ProvideCredentials for CredentialsAfterDelay {
        fn provide_credentials<'a>(&'a self) -> provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            provider::future::ProvideCredentials::new(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
                    sleep(self.delay).await;
                }
                Ok(Credentials::new(
                    "SYNTHETIC",
                    "invented",
                    None,
                    None,
                    "test",
                ))
            })
        }
    }
    let login = crate::SsoLogin::default();
    let never = NeverClient::new();
    let connection = login
        .scope(Connection::from_auth(
            ConnectionOptions::new("synthetic", "schema"),
            crate::auth::ConfiguredAuth {
                config: config()
                    .credentials_provider(SharedCredentialsProvider::new(CredentialsAfterDelay {
                        delay: credential_delay,
                        calls: AtomicUsize::new(0),
                    }))
                    .http_client(never.clone())
                    .sleep_impl(aws_smithy_async::rt::sleep::TokioSleep::new())
                    .build(),
                target: Some(crate::SsoLoginTarget {
                    profile: "synthetic".into(),
                    session: None,
                    config: None,
                }),
                role_binding: None,
            },
        ))
        .await
        .unwrap();
    let client = Client::from_conf(
        aws_sdk_athena::config::Builder::from(connection.aws_config())
            .timeout_config(
                TimeoutConfig::builder()
                    .operation_timeout(Duration::from_secs(1800))
                    .build(),
            )
            .build(),
    );
    let destination = QueryDestination::new(
        Some(&destination_workgroup(Some(destination_configuration()))),
        None,
        "synthetic-token",
    )
    .unwrap();
    let start = Instant::now();
    let cancellation = Arc::new(QueryCancellation::new());
    if let Some(after) = cancel_after {
        let token = cancellation.clone();
        tokio::spawn(async move {
            sleep(after).await;
            token.cancel();
        });
    }
    let guard = RequestGuard {
        connection: &connection,
        cancellation: &cancellation,
        deadline: start + deadline,
    };
    let result = login
        .scope(connection.submit_unload(
            &client,
            "UNLOAD (SELECT 1)".into(),
            &QueryOptions::default(),
            &destination,
            "synthetic-token",
            &guard,
        ))
        .await;
    if transmitted {
        assert!(
            matches!(result, Err(Error::QuerySubmission { outcome_unknown: true, request_token, .. }) if request_token == "synthetic-token")
        );
    } else {
        assert!(matches!(
            result,
            Err(Error::QueryInterrupted {
                query_id: None,
                reason: QueryInterruption::Cancelled,
                cancellation: CancellationStatus::NotSubmitted,
                ..
            })
        ));
    }
    assert_eq!(never.num_calls(), usize::from(transmitted));
    assert_eq!(start.elapsed(), expected_wait);
}

#[tokio::test]
async fn submission_errors_retain_token_and_modeled_guidance_without_signature_details() {
    for response in [
        json!({"__type": "InvalidRequestException", "Message": "check the configured output location", "AthenaErrorCode":"synthetic-extra"}),
        json!({"__type": "SignatureDoesNotMatch", "Message": "synthetic signed authentication detail"}),
        json!({}),
    ] {
        let status = if response.get("__type").is_some() {
            403
        } else {
            200
        };
        let expected_code = response["__type"].as_str().map(str::to_owned);
        let expected_message = if expected_code.as_deref() == Some("InvalidRequestException") {
            Some("check the configured output location")
        } else {
            None
        };
        let http = replay(vec![(200, workgroup()), (status, response)]);
        let conn = connection(http.clone()).await;
        let error = conn
            .execute_unload(
                "SELECT 1",
                &QueryOptions::default(),
                &QueryCancellation::new(),
            )
            .await
            .unwrap_err();
        if let Some(code) = &expected_code {
            let reply = error.request_failure().unwrap();
            let data = error.binding_response().unwrap().unwrap();
            let fields = data.as_object().unwrap();
            let detail = fields["Error"].as_object().unwrap();
            assert_eq!(detail["Code"].as_string(), Some(code.as_str()));
            assert_eq!(
                detail.get("Message").and_then(|v| v.as_string()),
                expected_message
            );
            if code == "SignatureDoesNotMatch" {
                let sdk = reply.data().unwrap();
                assert!(
                    sdk.as_object().unwrap()["Error"]
                        .as_object()
                        .unwrap()
                        .contains_key("Message")
                );
            }
            if code == "InvalidRequestException" {
                assert_eq!(
                    detail["AthenaErrorCode"].as_string(),
                    Some("synthetic-extra")
                );
            }
            assert_eq!(
                fields["ResponseMetadata"].as_object().unwrap()["RequestId"].as_string(),
                Some("synthetic-id")
            );
            assert!(!format!("{data:?}").contains("synthetic signed authentication detail"));
        } else {
            let data = error
                .binding_response()
                .unwrap()
                .expect("missing submission response");
            assert_eq!(
                data.as_object().unwrap()["ResponseMetadata"]
                    .as_object()
                    .unwrap()["RequestId"]
                    .as_string(),
                Some("synthetic-id")
            );
        }
        assert!(!format!("{error:?} {error}").contains("synthetic signed authentication detail"));
        let Error::QuerySubmission {
            code,
            message,
            request_token,
            outcome_unknown,
            ..
        } = &error
        else {
            panic!("expected a submission failure, got {error:?}");
        };
        assert_eq!(message.as_deref(), expected_message);
        assert_eq!(*outcome_unknown, expected_code.is_none());
        assert_eq!(error.remote_query_may_be_running(), *outcome_unknown);
        if let Some(expected_code) = expected_code {
            assert_eq!(code, &expected_code);
        } else {
            assert_eq!(code, "missing query ID; submission outcome unknown");
        }
        assert_eq!(requests(&http)[1].1["ClientRequestToken"], *request_token);
    }
}

#[tokio::test]
async fn submission_transport_failure_retains_token_and_marks_the_outcome_unknown() {
    use aws_smithy_http_client::test_util::dvr::RecordingClient;

    // Record the attempted submission even though it exhausts the replay and
    // receives a connector error instead of a service response.
    let http = RecordingClient::new(replay(vec![(200, workgroup())]));
    let connection = Connection::from_config(
        ConnectionOptions::new("synthetic", "synthetic_schema"),
        config().http_client(http.clone()).build(),
    )
    .await
    .unwrap();
    let error = connection
        .execute_unload(
            "SELECT 1",
            &QueryOptions::default(),
            &QueryCancellation::new(),
        )
        .await
        .unwrap_err();
    let Error::QuerySubmission {
        code,
        message,
        request_token,
        outcome_unknown,
        ..
    } = &error
    else {
        panic!("expected a submission failure, got {error:?}");
    };
    assert_eq!(code, "request failed; submission outcome unknown");
    assert_eq!(message, &None);
    assert!(Uuid::parse_str(request_token).is_ok());
    assert!(*outcome_unknown);
    assert!(error.remote_query_may_be_running());
    // The recorder copies request bodies in a background task. Wait for the
    // failed submission's complete body before checking its idempotency token.
    let events = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let traffic = serde_json::to_value(http.network_traffic()).unwrap();
            let events = traffic["events"].as_array().unwrap();
            if events.iter().any(|event| {
                event["connection_id"].as_u64() == Some(1)
                    && event["action"]["Eof"]["direction"] == "Request"
            }) {
                break events.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the recorder must capture the failed submission body");
    assert_eq!(
        events
            .iter()
            .filter_map(|event| event["action"].get("Request"))
            .map(|request| {
                request["request"]["headers"]["x-amz-target"][0]
                    .as_str()
                    .unwrap()
            })
            .collect::<Vec<_>>(),
        [
            "AmazonAthena.GetWorkGroup",
            "AmazonAthena.StartQueryExecution"
        ]
    );
    let body = events
        .iter()
        .filter(|event| {
            event["connection_id"].as_u64() == Some(1)
                && event["action"]["Data"]["direction"] == "Request"
        })
        .map(|event| event["action"]["Data"]["data"]["Utf8"].as_str().unwrap())
        .collect::<String>();
    let submitted: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(submitted["ClientRequestToken"], *request_token);
    assert!(events.iter().any(|event| {
        event["connection_id"].as_u64() == Some(1)
            && event["action"]["Response"]["response"]["Err"].is_string()
    }));
}

#[tokio::test]
async fn polling_failure_unknown_state_and_misdirected_manifest_request_a_stop() {
    let mut bad_manifest = execution("SUCCEEDED");
    bad_manifest["QueryExecution"]["Statistics"]["DataManifestLocation"] =
        json!("s3://other-synthetic/elsewhere/manifest.csv");
    let mut other = execution("FAILED");
    other["QueryExecution"]["QueryExecutionId"] = json!("another-query");
    for (status, response) in [
        (
            403,
            json!({"__type": "AccessDeniedException", "Message": "check the workgroup permission"}),
        ),
        (200, execution("UNKNOWN_FUTURE_STATE")),
        (200, bad_manifest),
        (200, other),
    ] {
        let execution = &response["QueryExecution"];
        let trusted = execution["QueryExecutionId"] == QUERY_ID;
        let state = execution["Status"]["State"].clone();
        let http = replay(vec![
            (200, workgroup()),
            (200, json!({"QueryExecutionId": QUERY_ID})),
            (status, response),
            (200, json!({})),
        ]);
        let conn = connection(http.clone()).await;
        let error = conn
            .execute_unload(
                "SELECT 1",
                &QueryOptions::default(),
                &QueryCancellation::new(),
            )
            .await
            .unwrap_err();
        if status == 403 {
            let data = error.binding_response().unwrap().unwrap();
            assert_eq!(
                data.as_object().unwrap()["Error"].as_object().unwrap()["Code"].as_string(),
                Some("AccessDeniedException")
            );
            assert!(
                matches!(&error, Error::QueryInterrupted { reason: QueryInterruption::RequestFailed { code, message, .. }, .. } if code == "AccessDeniedException" && message.as_deref() == Some("check the workgroup permission"))
            );
            assert!(error.to_string().contains("check the workgroup permission"));
        } else if trusted {
            let data = error
                .binding_response()
                .unwrap()
                .expect("missing rejected execution");
            let fields = data.as_object().unwrap();
            assert_eq!(
                fields["ResponseMetadata"].as_object().unwrap()["RequestId"].as_string(),
                Some("synthetic-id")
            );
            let status = &fields["QueryExecution"].as_object().unwrap()["Status"];
            assert_eq!(
                status.as_object().unwrap()["State"].as_string(),
                state.as_str()
            );
        } else {
            assert!(error.binding_response().unwrap().is_none());
        }
        assert!(
            matches!(error, Error::QueryInterrupted { query_id: Some(id), cancellation: CancellationStatus::Requested, .. } if id == QUERY_ID)
        );
        assert_eq!(requests(&http).last().unwrap().0, "StopQueryExecution");
    }
}

#[tokio::test]
async fn invalid_workgroup_settings_fail_before_submission() {
    let mut disabled = workgroup();
    disabled["WorkGroup"]["State"] = json!("DISABLED");
    let mut no_output = workgroup();
    no_output["WorkGroup"]["Configuration"]["ResultConfiguration"]
        .as_object_mut()
        .unwrap()
        .remove("OutputLocation");
    let mut client_encryption = workgroup();
    client_encryption["WorkGroup"]["Configuration"]["ResultConfiguration"]["EncryptionConfiguration"]
        ["EncryptionOption"] = json!("CSE_KMS");
    for body in [disabled, no_output, client_encryption] {
        let http = replay(vec![(200, body)]);
        assert!(matches!(
            connection(http.clone())
                .await
                .execute_unload(
                    "SELECT 1",
                    &QueryOptions::default(),
                    &QueryCancellation::new()
                )
                .await,
            Err(Error::InvalidSetting(_))
        ));
        assert_eq!(requests(&http).len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn guard_interrupts_an_inflight_request_without_waiting_for_its_response() {
    let connection = Connection::from_config(
        ConnectionOptions::new("synthetic", "schema"),
        config().http_client(NeverClient::new()).build(),
    )
    .await
    .unwrap();
    let token = QueryCancellation::new();
    let guard = RequestGuard {
        connection: &connection,
        cancellation: &token,
        deadline: Instant::now() + Duration::from_secs(2),
    };
    let result: Result<(), _> = guard.run(std::future::pending()).await;
    assert_eq!(result, Err(QueryInterruption::TimedOut));
    let guard = RequestGuard {
        connection: &connection,
        cancellation: &token,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    let (result, ()) = tokio::join!(guard.run::<()>(std::future::pending()), async {
        sleep(Duration::from_secs(1)).await;
        token.cancel();
    });
    assert_eq!(result, Err(QueryInterruption::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn sdk_transient_retries_keep_submission_token_and_destination_unchanged() {
    let http = replay(vec![
        (200, workgroup()),
        (500, json!({"__type": "InternalServerException"})),
        (200, json!({"QueryExecutionId": QUERY_ID})),
        (500, json!({"__type": "InternalServerException"})),
        (200, execution("SUCCEEDED")),
    ]);
    let connection = Connection::from_config(
        ConnectionOptions::new("synthetic", "schema"),
        config()
            .retry_config(RetryConfig::standard().with_max_attempts(2))
            .http_client(http.clone())
            .build(),
    )
    .await
    .unwrap();
    connection
        .execute_unload(
            "SELECT 1",
            &QueryOptions::default(),
            &QueryCancellation::new(),
        )
        .await
        .unwrap();
    let requests = requests(&http);
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[1].0, "StartQueryExecution");
    assert_eq!(requests[1].1, requests[2].1);
    assert_eq!(requests[3].0, "GetQueryExecution");
    assert_eq!(requests[3].1, requests[4].1);
}
