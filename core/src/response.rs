//! Conversion of modeled SDK responses for the language bindings.
use aws_smithy_schema::document::DiscriminatedDocumentExt;
use aws_smithy_schema::serde::{SerdeError, SerializableStruct};
use aws_smithy_types::DiscriminatedDocument;
pub use aws_smithy_types::{Document, Number};

use aws_sdk_athena::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::operation::{RequestId, RequestIdExt};
use std::any::Any;
use std::collections::HashMap;
use std::error::Error as StdError;
use std::sync::Arc;

pub fn document(value: &dyn SerializableStruct) -> Result<Document, SerdeError> {
    let encoded = DiscriminatedDocument::from_struct(value.schema(), value)?;
    Ok(encoded.into_document())
}

/// A single request failure. Keep the SDK reply available without printing
/// signed authentication diagnostics in Debug output.
#[derive(Clone)]
pub struct RequestFailure(Arc<dyn Model>);

impl std::fmt::Debug for RequestFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestFailure").finish_non_exhaustive()
    }
}

impl PartialEq for RequestFailure {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for RequestFailure {}

impl RequestFailure {
    pub(crate) fn new(error: impl Model) -> Self {
        Self(Arc::new(error))
    }

    pub fn sdk<T: 'static>(&self) -> Option<&T> {
        (self.0.as_ref() as &dyn Any).downcast_ref()
    }

    /// Full modeled SDK data. Like the SDK itself this can contain signed
    /// authentication diagnostics. Do not log it.
    pub fn data(&self) -> Result<Document, SerdeError> {
        self.0.data()
    }

    /// Keep signed diagnostics inside Rust when crossing the language boundary.
    pub fn binding_data(&self) -> Result<Document, SerdeError> {
        let mut data = self.data()?;
        if let Some(detail) = data
            .as_object_mut()
            .and_then(|v| v.get_mut("Error"))
            .and_then(Document::as_object_mut)
            && detail
                .get("Code")
                .and_then(Document::as_string)
                .is_none_or(crate::error::authentication_diagnostic)
        {
            detail.remove("Message");
        }
        Ok(data)
    }
}

pub(crate) trait Model: Any + Send + Sync {
    fn data(&self) -> Result<Document, SerdeError>;
}

type Object = HashMap<String, Document>;

fn put<T: Into<Document>>(fields: &mut Object, key: &str, value: Option<T>) {
    if let Some(value) = value {
        fields.insert(key.to_string(), value.into());
    }
}

fn metadata(
    fields: &mut Object,
    request: Option<&str>,
    extended: Option<&str>,
    status: Option<u16>,
) {
    let mut meta = Object::new();
    put(&mut meta, "RequestId", request);
    put(&mut meta, "HostId", extended);
    put(&mut meta, "HTTPStatusCode", status.map(i32::from));
    if !meta.is_empty() {
        fields.insert("ResponseMetadata".into(), meta.into());
    }
}

pub fn athena_output(
    value: &(impl SerializableStruct + RequestId),
) -> Result<Document, SerdeError> {
    let mut data = document(value)?;
    if let Some(fields) = data.as_object_mut() {
        metadata(fields, value.request_id(), None, None);
    }
    Ok(data)
}

fn modeled_error(source: &(dyn StdError + 'static)) -> Result<Document, SerdeError> {
    use aws_sdk_athena::types::error::*;
    if let Some(value) = source.downcast_ref::<InvalidRequestException>() {
        return document(value);
    }
    if let Some(value) = source.downcast_ref::<InternalServerException>() {
        return document(value);
    }
    if let Some(value) = source.downcast_ref::<TooManyRequestsException>() {
        return document(value);
    }
    if let Some(value) = source.downcast_ref::<MetadataException>() {
        return document(value);
    }
    let mut fields = Object::new();
    if let Some(value) = source.downcast_ref::<aws_sdk_s3::types::error::InvalidObjectState>() {
        put(
            &mut fields,
            "StorageClass",
            value.storage_class().map(|v| v.as_str()),
        );
        put(
            &mut fields,
            "AccessTier",
            value.access_tier().map(|v| v.as_str()),
        );
    }
    Ok(fields.into())
}

impl<E: StdError + ProvideErrorMetadata + Send + Sync + 'static> Model for SdkError<E> {
    fn data(&self) -> Result<Document, SerdeError> {
        let mut fields = Object::new();
        let kind = match self {
            Self::ConstructionFailure(_) => "ConstructionFailure",
            Self::TimeoutError(_) => "TimeoutError",
            Self::DispatchFailure(_) => "DispatchFailure",
            Self::ResponseError(_) => "ResponseError",
            Self::ServiceError(_) => "ServiceError",
            _ => "Unknown",
        };
        fields.insert("SdkError".into(), kind.into());
        if let Some(error) = self.as_service_error() {
            let mut detail = Object::new();
            put(&mut detail, "Code", error.code());
            if let Some(source) = error.source()
                && let Document::Object(model) = modeled_error(source)?
            {
                detail.extend(model);
            }
            if !detail.contains_key("Message") {
                put(&mut detail, "Message", error.message());
            }
            fields.insert("Error".into(), detail.into());
        }
        if let Some(raw) = self.raw_response() {
            metadata(
                &mut fields,
                self.request_id()
                    .or_else(|| self.as_service_error()?.meta().request_id()),
                self.extended_request_id(),
                Some(raw.status().as_u16()),
            );
        }
        Ok(fields.into())
    }
}

impl Model for aws_sdk_athena::operation::start_query_execution::StartQueryExecutionOutput {
    fn data(&self) -> Result<Document, SerdeError> {
        athena_output(self)
    }
}

impl Model for aws_smithy_types::byte_stream::error::Error {
    fn data(&self) -> Result<Document, SerdeError> {
        Ok(Object::from([("SdkError".into(), "ByteStreamError".into())]).into())
    }
}

impl Model for aws_credential_types::provider::error::CredentialsError {
    fn data(&self) -> Result<Document, SerdeError> {
        // Credential providers own access tokens and keys. Only modeled failures
        // can cross the binding, never a provider's arbitrary error text.
        let mut source = self.source();
        while let Some(cause) = source {
            if let Some(sdk) = cause
                .downcast_ref::<SdkError<aws_sdk_sts::operation::assume_role::AssumeRoleError>>()
            {
                return sdk.data();
            }
            if let Some(sdk) = cause.downcast_ref::<SdkError<aws_sdk_sso::operation::get_role_credentials::GetRoleCredentialsError>>() {
                return sdk.data();
            }
            source = cause.source();
        }
        Ok(Object::from([("SdkError".into(), "CredentialsError".into())]).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_athena::operation::{
        get_query_execution::GetQueryExecutionOutput, get_query_results::GetQueryResultsOutput,
        get_table_metadata::GetTableMetadataOutput, get_work_group::GetWorkGroupOutput,
        list_table_metadata::ListTableMetadataOutput,
        start_query_execution::StartQueryExecutionOutput,
        stop_query_execution::StopQueryExecutionOutput,
    };
    use aws_sdk_athena::types::error::InvalidRequestException;
    use aws_sdk_athena::types::{AthenaError, QueryExecution, QueryExecutionStatus};
    use aws_smithy_types::DateTime;

    #[test]
    fn nested_fields_reach_the_binding_without_a_field_list() {
        let status = QueryExecutionStatus::builder()
            .state_change_reason("long detail")
            .completion_date_time(DateTime::from_secs_and_nanos(123, 125_000_000))
            .athena_error(AthenaError::builder().error_message("short detail").build())
            .build();
        let execution = QueryExecution::builder()
            .status(status)
            .execution_parameters("one")
            .build();
        let output = GetQueryExecutionOutput::builder()
            .query_execution(execution)
            .build();
        let value = document(&output).unwrap();
        let execution = value.as_object().unwrap()["QueryExecution"]
            .as_object()
            .unwrap();
        let status = execution["Status"].as_object().unwrap();
        let details = status["AthenaError"].as_object().unwrap();
        assert_eq!(details["ErrorMessage"].as_string(), Some("short detail"));
        assert!(!details.contains_key("ErrorType"));
        assert_eq!(status["StateChangeReason"].as_string(), Some("long detail"));
        assert_eq!(
            status["CompletionDateTime"].as_number(),
            Some(&Number::Float(123.125))
        );
        assert_eq!(
            execution["ExecutionParameters"].as_array().unwrap()[0].as_string(),
            Some("one")
        );
    }

    #[test]
    fn all_athena_outputs_and_service_details_use_the_same_conversion() {
        let outputs: &[&dyn SerializableStruct] = &[
            &StartQueryExecutionOutput::builder()
                .query_execution_id("id")
                .build(),
            &GetWorkGroupOutput::builder().build(),
            &GetTableMetadataOutput::builder().build(),
            &ListTableMetadataOutput::builder()
                .next_token("next")
                .build(),
            &GetQueryResultsOutput::builder().update_count(1).build(),
            &StopQueryExecutionOutput::builder().build(),
        ];
        for output in outputs {
            assert!(document(*output).unwrap().is_object());
        }
        let error = InvalidRequestException::builder()
            .athena_error_code("synthetic")
            .build();
        let value = document(&error).unwrap();
        assert_eq!(
            value.as_object().unwrap()["AthenaErrorCode"].as_string(),
            Some("synthetic")
        );
    }
}
