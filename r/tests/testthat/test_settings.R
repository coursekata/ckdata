test_that("the default database is generic and explicit source settings take precedence", {
  withr::local_options(ckdata.schema = NULL)
  withr::local_envvar(CKDATA_SCHEMA = NA, CK_DATALAKE_SCHEMA = NA)
  expect_identical(ckdata_schema(), "default")
  withr::local_envvar(CKDATA_SCHEMA = "from_environment")
  expect_identical(ckdata_schema(), "from_environment")
  withr::local_options(ckdata.schema = "my_project")
  expect_identical(ckdata_schema(), "my_project")
  withr::local_options(ckdata.schema = NULL)
  withr::local_envvar(CKDATA_SCHEMA = "")
  expect_identical(ckdata_schema(), "default")
})

test_that("retired settings fail unless the current variable is set", {
  fixture <- local_native_connection()
  withr::local_options(ckdata.workgroup = NULL, ckdata.schema = NULL)
  withr::local_envvar(c(
    CKDATA_WORKGROUP = NA,
    CKDATA_SCHEMA = NA,
    CK_DATALAKE_WORKGROUP = "retired-workgroup",
    CK_DATALAKE_SCHEMA = "retired_schema"
  ))
  expect_error(
    ckdata_schema(),
    class = "ckdata_renamed_setting"
  )
  expect_error(
    DBI::dbConnect(ckdata(), schema = "explicit"),
    class = "ckdata_renamed_setting"
  )
  expect_length(fixture$calls$connections, 1L)

  withr::local_envvar(CKDATA_SCHEMA = "current_schema")
  expect_identical(ckdata_schema(), "current_schema")
})

test_that("connection settings reach the native boundary without changing AWS settings", {
  fixture <- local_native_connection()
  withr::local_options(
    ckdata.workgroup = NULL,
    ckdata.schema = NULL,
    ckdata.login = FALSE
  )
  withr::local_envvar(c(
    CKDATA_WORKGROUP = "new-workgroup",
    CKDATA_SCHEMA = "new_schema",
    CKDATA_PROFILE = "new-profile",
    CKDATA_REGION = "ap-southeast-2",
    CKDATA_ROLE_ARN = "arn:aws:iam::000000000000:role/new",
    CKDATA_OUTPUT_LOCATION = "s3://synthetic-new-results/",
    AWS_PROFILE = "standard-profile",
    AWS_REGION = "eu-central-1"
  ))
  aws <- Sys.getenv(c("AWS_PROFILE", "AWS_REGION"))
  configured <- DBI::dbConnect(ckdata())
  withr::defer(DBI::dbDisconnect(configured))
  expect_identical(
    tail(fixture$calls$connections, 1)[[1]],
    list(
      workgroup = "new-workgroup",
      schema = "new_schema",
      profile = "new-profile",
      region = "ap-southeast-2",
      role_arn = "arn:aws:iam::000000000000:role/new",
      output_location = "s3://synthetic-new-results/",
      sso = list(),
      login = FALSE
    )
  )
  explicit <- DBI::dbConnect(
    ckdata(),
    workgroup = "explicit",
    schema = "explicit",
    profile = NULL,
    region = NULL,
    role_arn = NULL,
    output_location = NULL
  )
  withr::defer(DBI::dbDisconnect(explicit))
  expect_identical(
    tail(fixture$calls$connections, 1)[[1]],
    list(
      workgroup = "explicit",
      schema = "explicit",
      profile = NULL,
      region = NULL,
      role_arn = NULL,
      output_location = NULL,
      sso = list(),
      login = FALSE
    )
  )
  expect_identical(Sys.getenv(c("AWS_PROFILE", "AWS_REGION")), aws)
})

test_that("missing and blank workgroups fail before opening a native connection", {
  fixture <- local_native_connection()
  withr::local_options(
    ckdata.workgroup = NULL,
    ckdata.schema = NULL,
    ckdata.login = FALSE
  )
  withr::local_envvar(CKDATA_WORKGROUP = NA)
  expect_error(DBI::dbConnect(ckdata()), class = "rlang_error")
  withr::local_envvar(CKDATA_WORKGROUP = "")
  expect_error(DBI::dbConnect(ckdata()), class = "rlang_error")
  expect_length(fixture$calls$connections, 1L)
})

test_that("managed lake helpers share the configured session", {
  fixture <- local_native_connection()
  rlang::local_bindings(
    con = NULL,
    tables = lake_state$tables[0, ],
    .env = lake_state
  )
  withr::local_envvar(
    CKDATA_WORKGROUP = "synthetic",
    CKDATA_PROFILE = "synthetic-profile",
    CKDATA_REGION = "eu-west-1",
    CKDATA_OUTPUT_LOCATION = NA,
    CKDATA_ROLE_ARN = NA
  )
  withr::local_options(ckdata.workgroup = NULL, ckdata.schema = "fixture")
  lake_tbl("types")
  withr::defer(lake_disconnect())
  expect_length(fixture$calls$queries, 0L)
  lake_query("SELECT id FROM types")
  lake_tbl("types")
  expect_identical(fixture$calls$queries, "SELECT id FROM types")
  managed <- lake_con()@state$handle
  explicit <- fixture$con@state$handle
  expect_false(identical(managed, explicit))
  handles <- list()
  local_mocked_bindings(
    native_head_object = function(object, uri) {
      handles <<- c(handles, list(object))
      expect_identical(uri, "s3://bucket/check")
      structure(list(value = TRUE), class = "metadata_fixture")
    }
  )
  result <- withVisible(lake_check_object("s3://bucket/check"))
  expect_true(result$value)
  expect_false(result$visible)
  expect_true(lake_check_object("s3://bucket/check", con = fixture$con))
  expect_identical(handles, list(managed, explicit))
  # The fixture opens one explicit connection; all managed calls share one more.
  expect_length(fixture$calls$connections, 2L)
  args <- tail(fixture$calls$connections, 1)[[1]]
  expect_identical(args$profile, "synthetic-profile")
  expect_identical(args$region, "eu-west-1")
  expect_false("s3_staging_dir" %in% names(args))
})

test_that("a serialized result is invalid even if its R state still says open", {
  con <- local_native_connection()$con
  result <- DBI::dbSendQuery(con, "SELECT synthetic")
  restored <- unserialize(serialize(result, NULL))
  expect_false(DBI::dbIsValid(restored))
  DBI::dbClearResult(result)
})

test_that("configuration changes replace a managed connection only after explicit disconnect", {
  fixture <- local_native_connection()
  rlang::local_bindings(con = fixture$con, .env = lake_state)
  withr::local_options(ckdata.workgroup = "synthetic")
  withr::local_envvar(CKDATA_ROLE_ARN = NA)
  expect_true(DBI::dbIsValid(fixture$con))
  expect_identical(lake_con(), fixture$con)
  withr::local_options(ckdata.workgroup = "changed-workgroup")
  expect_identical(lake_con(), fixture$con)
  expect_silent(lake_query("SELECT 1"))
  expect_identical(fixture$calls$queries, "SELECT 1")
  expect_length(fixture$calls$connections, 1L)
  expect_true(lake_disconnect())
  expect_false(DBI::dbIsValid(fixture$con))
  expect_true(lake_disconnect())
  replacement <- lake_con()
  withr::defer(lake_disconnect())
  expect_length(fixture$calls$connections, 2L)
  expect_true(DBI::dbIsValid(replacement))
  expect_identical(
    tail(fixture$calls$connections, 1)[[1]]$workgroup,
    "changed-workgroup"
  )
})

test_that("disconnecting an unused managed session never opens a connection", {
  fixture <- local_native_connection()
  rlang::local_bindings(con = NULL, .env = lake_state)
  expect_true(lake_disconnect())
  expect_length(fixture$calls$connections, 1L)
})
