//! Offline fixtures for compiled Python handoff tests.
use std::sync::Arc;

use arrow_array::types::TimestampMillisecondType;
use arrow_array::{
    ArrayRef, Int32Array, Int64Array, PrimitiveArray, RecordBatch, RecordBatchIterator, StringArray,
};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3_arrow::PyRecordBatchReader;

/// Invented values for testing the Python Arrow boundary without AWS credentials.
#[pyfunction]
#[pyo3(name = "_arrow_fixture")]
pub(super) fn arrow_fixture() -> PyResult<PyRecordBatchReader> {
    let columns: Vec<(&str, ArrayRef)> = vec![
        ("id", Arc::new(Int32Array::from(vec![1, 2]))),
        ("s_null", Arc::new(StringArray::from(vec![None, Some("a")]))),
        (
            "s_empty",
            Arc::new(StringArray::from(vec![Some(""), Some("b")])),
        ),
        (
            "big",
            Arc::new(Int64Array::from(vec![Some(9_007_199_254_740_993), None])),
        ),
        (
            "ts",
            Arc::new(PrimitiveArray::<TimestampMillisecondType>::from(vec![
                Some(1_792_154_096_789),
                None,
            ])),
        ),
    ];
    let batch =
        RecordBatch::try_from_iter(columns).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
    let schema = batch.schema();
    let reader = RecordBatchIterator::new(std::iter::once(Ok(batch)), schema);
    Ok(PyRecordBatchReader::new(Box::new(reader)))
}

/// A failed execution for testing Python exceptions without an AWS connection.
#[pyfunction]
#[pyo3(name = "_failed_query")]
pub(super) fn failed_query(classified: bool) -> PyResult<super::bridge::NativeJob> {
    super::bridge::spawn(ckdata::QueryCancellation::new(), false, async move {
        Err(ckdata::Error::QueryFailed {
            query_id: "synthetic-query".into(),
            response: {
                use ckdata::athena::{
                    operation::get_query_execution::GetQueryExecutionOutput,
                    types::{
                        AthenaError, QueryExecution, QueryExecutionState, QueryExecutionStatus,
                    },
                };
                let status = QueryExecutionStatus::builder()
                    .state(QueryExecutionState::Failed)
                    .set_state_change_reason((!classified).then(|| "long reason".into()))
                    .set_athena_error(classified.then(|| {
                        AthenaError::builder()
                            .error_category(2)
                            .error_type(1500)
                            .retryable(false)
                            .error_message("short reason")
                            .build()
                    }))
                    .build();
                let query = QueryExecution::builder()
                    .query_execution_id("synthetic-query")
                    .execution_parameters("parameter")
                    .status(status)
                    .build();
                Box::new(
                    GetQueryExecutionOutput::builder()
                        .query_execution(query)
                        .build(),
                )
            },
        })
    })
}

/// A pending worker for exercising Python interrupts without AWS access.
#[pyfunction]
#[pyo3(name = "_pending_job")]
pub(super) fn pending_job() -> PyResult<super::bridge::NativeJob> {
    let cancellation = ckdata::QueryCancellation::new();
    let cancel = cancellation.clone();
    super::bridge::spawn(cancellation, false, async move {
        cancel.cancelled().await;
        Err(ckdata::Error::QueryInterrupted {
            response: None,
            query_id: Some("synthetic".into()),
            reason: ckdata::QueryInterruption::Cancelled,
            cancellation: ckdata::CancellationStatus::Requested,
        })
    })
}
