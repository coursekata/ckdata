use crate::response::RequestFailure;
use aws_sdk_athena::error::ProvideErrorMetadata;

use crate::{Connection, Error};

const CATALOG: &str = "AwsDataCatalog";

pub use aws_sdk_athena::operation::list_table_metadata::ListTableMetadataOutput as TablePage;
pub use aws_sdk_athena::types::{Column as ColumnMetadata, TableMetadata};

impl Connection {
    /// Inspect this connection's workgroup configuration without submitting SQL.
    /// Harnesses can verify their expected output and scan limits before querying.
    pub async fn workgroup_configuration(
        &self,
    ) -> Result<aws_sdk_athena::types::WorkGroupConfiguration, Error> {
        let response = self.workgroup_response().await?;
        let group = response
            .work_group
            .filter(|group| group.state() == Some(&aws_sdk_athena::types::WorkGroupState::Enabled))
            .ok_or(Error::InvalidServiceResponse("GetWorkGroup"))?;
        group
            .configuration
            .ok_or(Error::InvalidServiceResponse("GetWorkGroup"))
    }

    pub async fn workgroup_response(
        &self,
    ) -> Result<aws_sdk_athena::operation::get_work_group::GetWorkGroupOutput, Error> {
        let client = aws_sdk_athena::Client::from_conf(
            aws_sdk_athena::config::Builder::from(self.aws_config())
                .timeout_config(
                    aws_sdk_athena::config::timeout::TimeoutConfig::builder()
                        .operation_timeout(self.request_timeout(std::time::Duration::from_secs(10)))
                        .build(),
                )
                .build(),
        );
        let response = client
            .get_work_group()
            .work_group(&self.options().workgroup)
            .send()
            .await
            .map_err(|error| Error::Service {
                operation: "GetWorkGroup",
                code: error
                    .as_service_error()
                    .and_then(|service| service.code())
                    .unwrap_or("request failed")
                    .to_owned(),
                message: crate::error::service_message(error.as_service_error()),
                response: RequestFailure::new(error),
            })?;
        Ok(response)
    }

    /// Discover table metadata without submitting a query or fetching result rows.
    pub async fn table_page(&self, next_token: Option<&str>) -> Result<TablePage, Error> {
        let response = aws_sdk_athena::Client::new(self.aws_config())
            .list_table_metadata()
            .catalog_name(CATALOG)
            .database_name(&self.options().schema)
            .work_group(&self.options().workgroup)
            .max_results(50)
            .set_next_token(next_token.map(str::to_owned))
            .send()
            .await
            .map_err(|error| Error::Service {
                operation: "ListTableMetadata",
                code: error
                    .as_service_error()
                    .and_then(|service| service.code())
                    .unwrap_or("request failed")
                    .to_owned(),
                message: crate::error::service_message(error.as_service_error()),
                response: RequestFailure::new(error),
            })?;
        Ok(response)
    }

    /// Open a table's catalog description. This never runs SELECT or UNLOAD.
    pub async fn table_metadata(&self, table: &str) -> Result<TableMetadata, Error> {
        self.table_metadata_response(table)
            .await?
            .table_metadata
            .ok_or(Error::InvalidServiceResponse("GetTableMetadata"))
    }

    pub async fn table_metadata_response(
        &self,
        table: &str,
    ) -> Result<aws_sdk_athena::operation::get_table_metadata::GetTableMetadataOutput, Error> {
        if table.trim().is_empty() || table.chars().any(char::is_control) {
            return Err(Error::InvalidSetting("table"));
        }
        let response = aws_sdk_athena::Client::new(self.aws_config())
            .get_table_metadata()
            .catalog_name(CATALOG)
            .database_name(&self.options().schema)
            .work_group(&self.options().workgroup)
            .table_name(table)
            .send()
            .await
            .map_err(|error| Error::Service {
                operation: "GetTableMetadata",
                code: error
                    .as_service_error()
                    .and_then(|service| service.code())
                    .unwrap_or("request failed")
                    .to_owned(),
                message: crate::error::service_message(error.as_service_error()),
                response: RequestFailure::new(error),
            })?;
        Ok(response)
    }
}
