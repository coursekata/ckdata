use crate::response::RequestFailure;
use aws_sdk_athena::operation::get_query_execution::GetQueryExecutionOutput;

/// Detailed SDK failures can contain signed diagnostics. Display and Debug
/// omit the underlying response.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid connection setting: {0}")]
    InvalidSetting(&'static str),
    #[error("no AWS region was resolved; configure a region or supply one explicitly")]
    MissingRegion,
    #[error("AWS credentials could not be loaded; check the selected profile and AWS sign-in")]
    CredentialsUnavailable { response: Option<RequestFailure> },
    #[error("AWS SSO sign-in is required for profile {profile}", profile = .target.profile)]
    SsoLoginRequired {
        target: crate::SsoLoginTarget,
        response: Option<RequestFailure>,
    },
    #[error("assuming the requested role failed ({code}){detail}", detail = message_suffix(.message))]
    AssumeRole {
        code: String,
        message: Option<String>,
        response: RequestFailure,
    },
    #[error("STS returned incomplete or expired role credentials")]
    InvalidRoleCredentials,
    #[error(
        "AWS identity {actual} does not match required role {expected}; no data access permitted"
    )]
    RoleIdentityMismatch { expected: String, actual: String },
    #[error("AWS {operation} failed ({code}){detail}", detail = message_suffix(.message))]
    Service {
        operation: &'static str,
        code: String,
        message: Option<String>,
        response: RequestFailure,
    },
    #[error("AWS {0} returned an incomplete response")]
    InvalidServiceResponse(&'static str),
    #[error("unsupported SQL: {0}")]
    InvalidQuery(&'static str),
    #[error("Athena query submission failed ({code}){detail}; request token {request_token}", detail = message_suffix(.message))]
    QuerySubmission {
        code: String,
        message: Option<String>,
        request_token: String,
        outcome_unknown: bool,
        response: Option<RequestFailure>,
    },
    #[error("Athena query {query_id} failed")]
    QueryFailed {
        query_id: String,
        response: Box<GetQueryExecutionOutput>,
    },
    #[error("Athena query {query_id:?} interrupted: {reason}; cancellation {cancellation}")]
    QueryInterrupted {
        response: Option<Box<GetQueryExecutionOutput>>,
        query_id: Option<String>,
        reason: crate::QueryInterruption,
        cancellation: crate::CancellationStatus,
    },
    #[error("Athena query {query_id} result: {reason}")]
    Result {
        query_id: String,
        reason: crate::ResultError,
    },
    #[error("Athena query {query_id} empty-result schema recovery: {source}")]
    SchemaRecovery {
        query_id: String,
        #[source]
        source: Box<Error>,
    },
}

impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl Error {
    pub fn binding_response(
        &self,
    ) -> Result<Option<crate::response::Document>, aws_smithy_schema::serde::SerdeError> {
        match self {
            Self::QueryFailed { response, .. }
            | Self::QueryInterrupted {
                response: Some(response),
                ..
            } => crate::response::athena_output(response.as_ref()).map(Some),
            Self::SchemaRecovery { source, .. } => source.binding_response(),
            _ => self
                .request_failure()
                .map(RequestFailure::binding_data)
                .transpose(),
        }
    }

    pub fn request_failure(&self) -> Option<&RequestFailure> {
        match self {
            Self::Service { response, .. } | Self::AssumeRole { response, .. } => Some(response),
            Self::QuerySubmission { response, .. }
            | Self::SsoLoginRequired { response, .. }
            | Self::CredentialsUnavailable { response } => response.as_ref(),
            Self::QueryInterrupted {
                reason: crate::QueryInterruption::RequestFailed { response, .. },
                ..
            }
            | Self::Result {
                reason:
                    crate::ResultError::Interrupted(crate::QueryInterruption::RequestFailed {
                        response,
                        ..
                    }),
                ..
            } => Some(response),
            Self::SchemaRecovery { source, .. } => source.request_failure(),
            _ => None,
        }
    }

    /// Identify the execution that failed, including a follow-up query used
    /// to recover the schema of an empty result.
    pub fn query_failure(&self) -> Option<(&str, &GetQueryExecutionOutput)> {
        match self {
            Self::QueryFailed {
                query_id, response, ..
            } => Some((query_id, response)),
            Self::SchemaRecovery { source, .. } => source.query_failure(),
            _ => None,
        }
    }

    /// Whether a query may still be running after this failure. Hosts should
    /// preserve this warning even when another condition caused their cleanup.
    pub fn remote_query_may_be_running(&self) -> bool {
        match self {
            Self::QuerySubmission {
                outcome_unknown, ..
            } => *outcome_unknown,
            Self::QueryInterrupted { cancellation, .. } => {
                *cancellation == crate::CancellationStatus::Unconfirmed
            }
            Self::SchemaRecovery { source, .. } => source.remote_query_may_be_running(),
            _ => false,
        }
    }

    /// Retain cancellation status through nested empty-schema recovery errors.
    pub fn cancellation_status(&self) -> Option<crate::CancellationStatus> {
        match self {
            Self::QueryInterrupted { cancellation, .. } => Some(*cancellation),
            Self::SchemaRecovery { source, .. } => source.cancellation_status(),
            _ => None,
        }
    }
}

/// Copy modeled service guidance, excluding authentication diagnostics that can
/// contain signed request details. Credential-provider failures stay generic.
pub(crate) fn service_message(
    service: Option<&impl aws_sdk_athena::error::ProvideErrorMetadata>,
) -> Option<String> {
    let service = service?;
    if authentication_diagnostic(service.code()?) {
        return None;
    }
    service
        .message()
        .filter(|message| !message.is_empty())
        .map(str::to_owned)
}

pub(crate) fn authentication_diagnostic(code: &str) -> bool {
    let code = code.to_ascii_lowercase();
    ["signature", "token", "credential", "auth", "accesskey"]
        .iter()
        .any(|part| code.contains(part))
        || matches!(
            code.as_str(),
            "unrecognizedclientexception" | "requestexpired" | "invalidsecurity"
        )
}

pub(crate) fn message_suffix(message: &Option<String>) -> String {
    message
        .as_deref()
        .map(|message| format!(": {message}"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_smithy_types::error::ErrorMetadata;

    #[test]
    fn cancellation_metadata_survives_schema_recovery() {
        for cancellation in [
            crate::CancellationStatus::NotSubmitted,
            crate::CancellationStatus::Requested,
            crate::CancellationStatus::Unconfirmed,
        ] {
            let error = Error::SchemaRecovery {
                query_id: "original".into(),
                source: Box::new(Error::QueryInterrupted {
                    response: None,
                    query_id: Some("recovery".into()),
                    reason: crate::QueryInterruption::Cancelled,
                    cancellation,
                }),
            };
            assert_eq!(error.cancellation_status(), Some(cancellation));
            assert_eq!(error.query_failure(), None);
            assert_eq!(
                error.remote_query_may_be_running(),
                cancellation == crate::CancellationStatus::Unconfirmed
            );
        }
    }

    #[test]
    fn submission_uncertainty_is_independent_of_service_message() {
        for outcome_unknown in [false, true] {
            let error = Error::QuerySubmission {
                code: "synthetic".into(),
                message: Some("outcome unknown in user-facing guidance".into()),
                request_token: "synthetic".into(),
                outcome_unknown,
                response: None,
            };
            assert_eq!(error.remote_query_may_be_running(), outcome_unknown);
            assert_eq!(error.cancellation_status(), None);
        }
    }

    #[test]
    fn modeled_guidance_is_displayed_without_exposing_authentication_details() {
        for code in ["AccessDenied", "InvalidRequestException", "NoSuchKey"] {
            let metadata = ErrorMetadata::builder()
                .code(code)
                .message("check the configured output location")
                .build();
            let error = Error::Service {
                operation: "test",
                code: code.into(),
                message: service_message(Some(&metadata)),
                response: RequestFailure::new(aws_sdk_athena::error::SdkError::<
                    aws_sdk_athena::operation::get_query_execution::GetQueryExecutionError,
                >::construction_failure("synthetic")),
            };
            assert!(
                error
                    .to_string()
                    .contains("check the configured output location")
            );
        }
        for code in [
            "SignatureDoesNotMatch",
            "InvalidSignatureException",
            "IncompleteSignature",
            "InvalidClientTokenId",
            "ExpiredTokenException",
            "UnrecognizedClientException",
            "RequestExpired",
            "InvalidSecurity",
        ] {
            let metadata = ErrorMetadata::builder()
                .code(code)
                .message("synthetic signed authentication detail")
                .build();
            let error = Error::Service {
                operation: "test",
                code: code.into(),
                message: service_message(Some(&metadata)),
                response: RequestFailure::new(aws_sdk_athena::error::SdkError::<
                    aws_sdk_athena::operation::get_query_execution::GetQueryExecutionError,
                >::construction_failure("synthetic")),
            };
            assert!(matches!(&error, Error::Service { message: None, .. }));
            assert!(
                !format!("{error:?} {error}").contains("synthetic signed authentication detail")
            );
        }
    }
}
