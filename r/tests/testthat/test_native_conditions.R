test_that("lake_query preserves Athena fields from a failed native job", {
  fixture <- local_native_connection()
  testthat::local_mocked_bindings(
    native_query = function(...) native_probe_failed_query(TRUE),
    .package = "ckdata"
  )
  cnd <- rlang::catch_cnd(
    lake_query("SELECT synthetic", con = fixture$con),
    classes = "error"
  )
  expect_s3_class(cnd, "ckdata_query_failed")
  expect_s3_class(cnd, "ckdata_native_error")
  expect_false("responses" %in% names(cnd))
  expect_identical(cnd$query_id, "synthetic-query")
  execution <- cnd$response$QueryExecution
  expect_identical(execution$QueryExecutionId, cnd$query_id)
  expect_identical(execution$ExecutionParameters, list("parameter"))
  expect_null(execution$Status$StateChangeReason)
  detail <- execution$Status$AthenaError
  expect_identical(detail$ErrorCategory, 2L)
  expect_identical(detail$ErrorType, 1500L)
  expect_false(detail$Retryable)
  expect_identical(detail$ErrorMessage, "short reason")
  expect_match(conditionMessage(cnd), detail$ErrorMessage, fixed = TRUE)
  expect_null(cnd$cancellation)
  expect_false(cnd$remote_may_be_running)
})

test_that("an object check preserves the native failure without inventing a query", {
  fixture <- local_native_connection()
  response <- list(
    SdkError = "ServiceError",
    ResponseMetadata = list(HTTPStatusCode = 403L, RequestId = "synthetic")
  )
  testthat::local_mocked_bindings(
    native_head_object = function(object, uri) {
      native_probe_job(pending = FALSE)
    },
    native_job_value = function(job) {
      list(
        success = FALSE,
        error = list(message = "synthetic", response = response)
      )
    },
    .package = "ckdata"
  )
  cnd <- rlang::catch_cnd(
    lake_check_object("s3://bucket/marker", con = fixture$con),
    classes = "error"
  )
  expect_s3_class(cnd, "ckdata_native_error")
  expect_false(inherits(cnd, "ckdata_query_failed"))
  expect_null(cnd$query_id)
  expect_identical(cnd$response, response)
})

test_that("an unclassified query failure retains its ID and unknown retry advice", {
  cnd <- rlang::catch_cnd(
    native_wait(native_probe_failed_query(FALSE)),
    classes = "error"
  )
  expect_s3_class(cnd, "ckdata_query_failed")
  expect_identical(cnd$query_id, "synthetic-query")
  status <- cnd$response$QueryExecution$Status
  expect_identical(status$State, "FAILED")
  expect_identical(status$StateChangeReason, "long reason")
  expect_match(conditionMessage(cnd), status$StateChangeReason, fixed = TRUE)
  expect_false("AthenaError" %in% names(status))
})

test_that("native errors retain structured cancellation fields", {
  testthat::local_mocked_bindings(
    native_job_value = function(job) {
      list(
        success = FALSE,
        error = list(
          message = "synthetic failure",
          cancellation = "unconfirmed",
          remote_may_be_running = TRUE
        )
      )
    },
    .package = "ckdata"
  )
  cnd <- rlang::catch_cnd(native_value(NULL), classes = "error")
  expect_s3_class(cnd, "ckdata_native_error")
  expect_identical(cnd$cancellation, "unconfirmed")
  expect_false(inherits(cnd, "ckdata_query_failed"))
  expect_true(cnd$remote_may_be_running)
})

test_that("native SSO metadata produces a typed condition for connection recovery", {
  target <- list(profile = "synthetic", session = "fixture-session")
  testthat::local_mocked_bindings(
    native_job_value = function(job) {
      list(
        success = FALSE,
        error = list(message = "AWS SSO sign-in required", sso_login = target)
      )
    },
    .package = "ckdata"
  )
  condition <- rlang::catch_cnd(native_value(NULL), classes = "error")
  expect_s3_class(condition, "ckdata_sso_login_required")
  expect_s3_class(condition, "ckdata_native_error")
  expect_identical(condition$sso_login, target)
})

test_that("cancellation cleanup uses structured status rather than English messages", {
  testthat::local_mocked_bindings(
    native_cancel = function(job) NULL,
    native_ready = function(job) TRUE,
    .package = "ckdata"
  )
  testthat::local_mocked_bindings(
    native_job_value = function(job) {
      list(
        success = FALSE,
        error = list(
          message = "query may be active",
          cancellation = "unconfirmed",
          remote_may_be_running = TRUE
        )
      )
    },
    .package = "ckdata"
  )
  warning <- expect_warning(
    drain_native_job(NULL),
    class = "ckdata_cancellation_warning"
  )
  expect_identical(warning$cancellation, "unconfirmed")
  withr::local_options(warn = 2)
  notice <- expect_message(drain_native_job(NULL))
  expect_match(
    conditionMessage(notice),
    conditionMessage(warning),
    fixed = TRUE
  )
  testthat::local_mocked_bindings(
    native_job_value = function(job) {
      list(
        success = FALSE,
        error = list(
          message = "unconfirmed and outcome unknown are only text",
          cancellation = NULL,
          remote_may_be_running = FALSE
        )
      )
    },
    .package = "ckdata"
  )
  expect_no_warning(drain_native_job(NULL))
})

test_that("native handle errors become rlang conditions with their cause", {
  cnd <- rlang::catch_cnd(native_value(NULL), classes = "error")
  expect_s3_class(cnd, "ckdata_native_error")
  expect_s3_class(cnd$parent, "error")
  expect_gt(nrow(cnd$trace), 0L)
})

test_that("a cancelled native job signals an error with a trace", {
  job <- native_probe_job(pending = TRUE)
  native_cancel(job)
  cnd <- rlang::catch_cnd(native_wait(job), classes = "error")
  expect_s3_class(cnd, "ckdata_native_error")
  expect_gt(nrow(cnd$trace), 0L)
  expect_false(cnd$remote_may_be_running)
})
