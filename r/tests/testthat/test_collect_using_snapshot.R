test_that("snapshots are reused while fresh and replaced on request", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1:3))
  q <- fixture$query
  dir <- withr::local_tempdir()

  first <- collect_using_snapshot(q, dir = dir)
  expect_identical(first$x, 1:3)
  expect_length(list.files(dir, pattern = "\\.parquet$"), 1L)

  # Change the underlying data; the same query should still return the snapshot's rows.
  DBI::dbExecute(fixture$source, "INSERT INTO t (x) VALUES (4)")
  cached <- collect_using_snapshot(q, dir = dir)
  expect_identical(cached, first)
  expect_length(fixture$calls$queries, 1L)

  # refresh = TRUE re-runs and sees the new row.
  refreshed <- collect_using_snapshot(q, refresh = TRUE, dir = dir)
  expect_identical(refreshed$x, 1:4)
  expect_length(fixture$calls$queries, 2L)
})

test_that("snapshots and frozen copies publish in directories containing spaces", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- fs::path(withr::local_tempdir(), "my snapshots", "nested directory")

  saved <- collect_using_snapshot(fixture$query, dir = dir)
  snapshot <- collect_using_snapshot(
    fixture$query,
    freshness = "never",
    name = "baseline",
    dir = dir
  )
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (2)")
  refreshed <- collect_using_snapshot(fixture$query, refresh = TRUE, dir = dir)

  expect_identical(saved$x, 1L)
  expect_identical(snapshot, saved)
  expect_identical(refreshed$x, 1:2)
  expect_identical(
    collect_using_snapshot(
      fixture$query,
      freshness = "never",
      name = "baseline",
      dir = dir
    ),
    snapshot
  )
  expect_length(fixture$calls$queries, 3L)
  expect_length(fs::dir_ls(dir, all = TRUE), 2L)
})

test_that("reused and fresh frames retain the current query's grouping", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(team = c("a", "a", "b"), x = 1:3))
  query <- fixture$query
  dir <- withr::local_tempdir()
  plain <- collect_using_snapshot(query, dir = dir)
  grouped <- dplyr::group_by(query, team)
  expected <- dplyr::tbl(fixture$source, "t") |>
    dplyr::group_by(team) |>
    dplyr::collect()

  # Grouping alone does not change SQL, so this first call reuses the plain snapshot.
  for (refresh in c(FALSE, TRUE)) {
    actual <- collect_using_snapshot(grouped, refresh = refresh, dir = dir)
    expect_identical(actual, expected)
    expect_equal(
      dplyr::summarise(actual, n = dplyr::n()),
      dplyr::summarise(expected, n = dplyr::n())
    )
  }
  expect_identical(collect_using_snapshot(query, dir = dir), plain)
})

test_that("snapshots and frozen copies survive reconnecting to the same source", {
  local_snapshot_policy()
  fixture <- local_native_connection()
  query <- dplyr::tbl(fixture$con, "types") |> dplyr::select(id, big)
  directory <- withr::local_tempdir()
  saved <- collect_using_snapshot(query, dir = directory)
  snapshot <- collect_using_snapshot(
    query,
    freshness = "never",
    name = "baseline",
    dir = directory
  )
  expect_length(fixture$calls$queries, 2L)
  DBI::dbDisconnect(fixture$con)

  con <- DBI::dbConnect(
    ckdata(),
    workgroup = "synthetic",
    schema = "fixture",
    role_arn = NULL
  )
  withr::defer(DBI::dbDisconnect(con))
  rebuilt <- dplyr::tbl(con, "types") |> dplyr::select(id, big)
  testthat::local_mocked_bindings(
    native_query = function(...) {
      rlang::abort("a reusable snapshot must not submit a query")
    },
    .package = "ckdata"
  )
  expect_identical(collect_using_snapshot(rebuilt, dir = directory), saved)
  expect_identical(
    collect_using_snapshot(
      rebuilt,
      freshness = "never",
      name = "baseline",
      dir = directory
    ),
    snapshot
  )
  expect_length(list.files(directory, pattern = "[.]parquet$"), 2L)
})

test_that("a failed publication returns fresh data and preserves the previous file", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1:3))
  query <- fixture$query
  dir <- withr::local_tempdir()
  previous <- collect_using_snapshot(query, dir = dir)
  DBI::dbExecute(fixture$source, "INSERT INTO t (x) VALUES (4)")
  testthat::local_mocked_bindings(
    file_move = function(path, new_path) {
      expect_true(file.exists(new_path))
      expect_identical(
        tibble::as_tibble(arrow::read_parquet(new_path)),
        previous
      )
      rlang::abort("synthetic cache publication failure")
    },
    .package = "fs"
  )
  expect_warning(
    fresh <- collect_using_snapshot(query, refresh = TRUE, dir = dir),
    class = "ckdata_snapshot_save_failed"
  )
  expect_identical(fresh$x, 1:4)
  expect_identical(collect_using_snapshot(query, dir = dir), previous)
  expect_length(list.files(dir, pattern = "[.]parquet$"), 1L)
})

test_that("reusing a snapshot is silent unless ckdata.verbose is TRUE", {
  local_snapshot_policy()
  withr::local_options(ckdata.verbose = FALSE)
  q <- local_snapshot_tbl(data.frame(x = 1:3))$query
  dir <- withr::local_tempdir()
  collect_using_snapshot(q, dir = dir)

  expect_no_message(collect_using_snapshot(q, dir = dir))

  withr::local_options(ckdata.verbose = TRUE)
  expect_message(
    collect_using_snapshot(q, dir = dir),
    fs::path_abs(fs::dir_ls(dir)),
    fixed = TRUE
  )
})

test_that("a snapshot taken while exploring does not hand flagged columns to publish mode", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(
    data.frame(class_id = 1:2, is_test = FALSE),
    "int_classes"
  )
  q <- fixture$query
  dir <- withr::local_tempdir()
  collect_using_snapshot(q, dir = dir)

  withr::local_options(
    ckdata.mode = "publish",
    ckdata.allow = list(int_classes = "class_id")
  )
  expect_warning(
    out <- collect_using_snapshot(q, dir = dir),
    class = "ckdata_flagged_columns"
  )
  expect_named(out, "class_id")
  expect_identical(out$class_id, 1:2)
  expect_match(
    tail(fixture$calls$queries, 1),
    'SELECT "class_id"',
    fixed = TRUE
  )
})

test_that("collection checks column policy once on both hits and misses", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(
    data.frame(class_id = 1:2, is_test = FALSE),
    "int_classes"
  )
  q <- fixture$query
  dir <- withr::local_tempdir()
  withr::local_options(ckdata.mode = "audit")

  expect_length(
    testthat::capture_warnings(first <- collect_using_snapshot(q, dir = dir)),
    1L
  )
  DBI::dbExecute(fixture$source, "INSERT INTO int_classes VALUES (3, 0)")
  expect_length(
    testthat::capture_warnings(second <- collect_using_snapshot(q, dir = dir)),
    1L
  )

  # Audit mode leaves the query as it is, so the second call is served from the first call's snapshot.
  expect_equal(second, first)
  expect_length(fixture$calls$queries, 1L)
})

test_that("independent generic DBI connections never reuse each other's rows", {
  local_snapshot_policy()
  first <- local_memory_tbl(data.frame(x = 1L))
  second <- local_memory_tbl(data.frame(x = 2L))
  dir <- file.path(withr::local_tempdir(), "snapshots")
  expect_error(collect_using_snapshot(first, dir = dir), class = "rlang_error")
  expect_false(dir.exists(dir))
  expect_identical(
    collect_using_snapshot(
      first,
      dir = dir,
      source = list(database = "invented-a")
    )$x,
    1L
  )
  expect_identical(
    collect_using_snapshot(
      second,
      dir = dir,
      source = list(database = "invented-b")
    )$x,
    2L
  )
  expect_identical(
    collect_using_snapshot(
      first,
      dir = dir,
      source = list(database = "invented-a")
    )$x,
    1L
  )
  expect_length(list.files(dir, pattern = "[.]parquet$"), 2L)
})

test_that("explicit generic source contexts allow stable reuse and isolate access", {
  local_snapshot_policy()
  query <- local_memory_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  source <- list(database = "invented", principal = "reader-a")
  first <- collect_using_snapshot(query, dir = dir, source = source)
  DBI::dbExecute(dbplyr::remote_con(query), "INSERT INTO t VALUES (2)")
  withr::local_options(
    ckdata.mode = "publish",
    ckdata.allow = list(unrelated = "x")
  )
  expect_identical(
    collect_using_snapshot(query, dir = dir, source = source),
    first
  )
  expect_identical(
    collect_using_snapshot(
      query,
      dir = dir,
      source = list(database = "invented", principal = "reader-b")
    )$x,
    1:2
  )
})

test_that("generic DBI snapshots do not inherit lake policy from a matching table path", {
  local_snapshot_policy()
  fixture <- local_native_connection()
  local_lake_session(fixture$con)
  table <- DBI::Id(schema = "main", table = "int_example")
  registered <- dplyr::tbl(fixture$con, table, vars = c("id", "value"))
  register_lake_table(registered)
  source <- local_memory_con(data.frame(id = 9L, value = 10L), "int_example")
  query <- dplyr::tbl(source, dbplyr::sql('SELECT * FROM "main"."int_example"'))
  withr::local_options(
    ckdata.mode = "publish",
    ckdata.allow = list(int_example = "id")
  )
  expect_no_warning(
    frame <- collect_using_snapshot(
      query,
      dir = withr::local_tempdir(),
      source = list(database = "unrelated")
    )
  )
  expect_identical(frame, tibble::tibble(id = 9L, value = 10L))
})

test_that("frozen copies are taken once, with or without a name", {
  fixture <- local_snapshot_tbl(data.frame(x = 1:3))
  q <- fixture$query
  dir <- withr::local_tempdir()
  original <- collect_using_snapshot(q, freshness = "never", dir = dir)
  baseline <- collect_using_snapshot(
    q,
    freshness = "never",
    name = "baseline",
    dir = dir
  )
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (4)")
  expect_identical(
    collect_using_snapshot(q, freshness = "never", dir = dir),
    original
  )
  expect_identical(
    collect_using_snapshot(
      q,
      freshness = "never",
      name = "baseline",
      dir = dir
    ),
    baseline
  )
  expect_length(fixture$calls$queries, 2L)
  expect_identical(
    collect_using_snapshot(q, freshness = "never", name = "next", dir = dir)$x,
    1:4
  )
  expect_identical(
    collect_using_snapshot(
      q,
      freshness = "never",
      name = "baseline",
      dir = file.path(dir, "elsewhere")
    )$x,
    1:4
  )
})

test_that("a frozen freshness from the option freezes without one in the call", {
  withr::local_options(ckdata.freshness = "never")
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  announced <- expect_message(
    first <- collect_using_snapshot(fixture$query, dir = dir)
  )
  expect_match(
    conditionMessage(announced),
    fs::path_abs(fs::dir_ls(dir)),
    fixed = TRUE
  )
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (2)")
  expect_no_message(
    expect_identical(collect_using_snapshot(fixture$query, dir = dir), first)
  )
  expect_length(fixture$calls$queries, 1L)
})

test_that("a frozen freshness on the table freezes the result", {
  withr::local_options(ckdata.freshness = NULL)
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  from_table <- lake_tbl("t", schema = "main", freshness = "never")
  suppressMessages(first <- collect_using_snapshot(from_table, dir = dir))
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (2)")
  expect_identical(collect_using_snapshot(from_table, dir = dir), first)
  expect_length(list.files(dir, pattern = "^frozen-"), 1L)
  expect_length(fixture$calls$queries, 1L)
})

test_that("concurrent frozen misses retain and return the first publication", {
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  query <- fixture$query
  dir <- withr::local_tempdir()
  competing <- FALSE
  testthat::local_mocked_bindings(
    dbGetQueryArrow = function(conn, statement, ...) {
      if (!competing) {
        competing <<- TRUE
        expect_identical(
          collect_using_snapshot(
            query,
            freshness = "never",
            name = "baseline",
            dir = dir
          )$x,
          2L
        )
        value <- 1L
      } else {
        value <- 2L
      }
      nanoarrow::as_nanoarrow_array_stream(arrow::Table$create(x = value))
    },
    .package = "DBI"
  )
  expect_identical(
    collect_using_snapshot(
      query,
      freshness = "never",
      name = "baseline",
      dir = dir
    )$x,
    2L
  )
  expect_identical(
    collect_using_snapshot(
      query,
      freshness = "never",
      name = "baseline",
      dir = dir
    )$x,
    2L
  )
  expect_length(list.files(dir, all.files = TRUE, no.. = TRUE), 1L)
})

test_that("an unreadable concurrent frozen copy is preserved and reported", {
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  link <- fs::link_create
  testthat::local_mocked_bindings(
    link_create = function(path, new_path, symbolic) {
      writeLines("broken competing snapshot", new_path)
      link(path, new_path, symbolic = symbolic)
    },
    .package = "fs"
  )
  expect_no_warning(expect_error(
    collect_using_snapshot(
      fixture$query,
      freshness = "never",
      name = "baseline",
      dir = dir
    ),
    class = "ckdata_snapshot_unreadable"
  ))
  files <- list.files(dir, all.files = TRUE, no.. = TRUE, full.names = TRUE)
  expect_length(files, 1L)
  expect_identical(readLines(files), "broken competing snapshot")
})

test_that("snapshots go to the call's folder, then the option's, then ckdata-snapshots", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  withr::local_dir(dir)
  withr::local_options(ckdata.snapshot_dir = NULL)
  collect_using_snapshot(fixture$query)
  collect_using_snapshot(fixture$query, freshness = "never")
  expect_length(list.files("ckdata-snapshots", pattern = "[.]parquet$"), 2L)

  withr::local_options(ckdata.snapshot_dir = "chosen")
  collect_using_snapshot(fixture$query)
  expect_length(list.files("chosen", pattern = "[.]parquet$"), 1L)
  expect_false(file.exists("chosen/.gitignore"))
  collect_using_snapshot(fixture$query, dir = "explicit")
  expect_length(list.files("explicit", pattern = "[.]parquet$"), 1L)
  expect_length(list.files("chosen", pattern = "[.]parquet$"), 1L)
})

test_that("only the folder ckdata creates by default is excluded from git", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  withr::local_dir(dir)
  withr::local_options(ckdata.snapshot_dir = NULL)
  collect_using_snapshot(fixture$query)
  expect_identical(readLines("ckdata-snapshots/.gitignore"), "*")

  collect_using_snapshot(fixture$query, dir = "chosen")
  expect_false(file.exists("chosen/.gitignore"))

  dir.create("mine")
  withr::local_dir("mine")
  dir.create("ckdata-snapshots")
  collect_using_snapshot(fixture$query)
  expect_false(file.exists("ckdata-snapshots/.gitignore"))
})

test_that("without a freshness the result is fetched each time, unsaved, with one warning", {
  withr::local_options(ckdata.freshness = NULL)
  rlang::reset_warning_verbosity("ckdata_no_freshness")
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  expect_warning(
    collect_using_snapshot(fixture$query, dir = dir),
    class = "ckdata_no_freshness"
  )
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (2)")
  expect_no_warning(
    expect_identical(collect_using_snapshot(fixture$query, dir = dir)$x, 1:2)
  )
  expect_length(fixture$calls$queries, 2L)
  expect_length(list.files(dir), 0L)
})

test_that("an explicit always fetches each time, unsaved, without a warning", {
  withr::local_options(ckdata.freshness = daily_at("00:00", "UTC"))
  rlang::reset_warning_verbosity("ckdata_no_freshness")
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  expect_no_warning(
    collect_using_snapshot(fixture$query, freshness = "always", dir = dir)
  )
  DBI::dbExecute(fixture$source, "INSERT INTO t VALUES (2)")
  expect_identical(
    collect_using_snapshot(fixture$query, freshness = "always", dir = dir)$x,
    1:2
  )
  expect_length(list.files(dir), 0L)
})

test_that("an environment can turn snapshots off, and the option overrides it", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  withr::local_options(ckdata.snapshots = NULL)
  withr::local_envvar(CKDATA_SNAPSHOTS = "false")
  expect_error(
    collect_using_snapshot(fixture$query, dir = dir),
    class = "ckdata_snapshots_off"
  )
  expect_length(fixture$calls$queries, 0L)
  expect_length(list.files(dir), 0L)

  withr::local_options(ckdata.snapshots = TRUE)
  expect_identical(collect_using_snapshot(fixture$query, dir = dir)$x, 1L)

  withr::local_options(ckdata.snapshots = NULL)
  withr::local_envvar(CKDATA_SNAPSHOTS = "no")
  expect_error(
    collect_using_snapshot(fixture$query, dir = dir),
    class = "rlang_error"
  )
  expect_length(fixture$calls$queries, 1L)
})

test_that("a read-only folder fails before the query, but still serves a fresh snapshot", {
  skip_on_os("windows")
  skip_if(Sys.info()[["effective_user"]] == "root", "root writes anywhere")
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  first <- collect_using_snapshot(fixture$query, dir = dir)
  Sys.chmod(dir, "0555")
  withr::defer(Sys.chmod(dir, "0755"))

  expect_identical(collect_using_snapshot(fixture$query, dir = dir), first)
  expect_error(
    collect_using_snapshot(fixture$query, refresh = TRUE, dir = dir),
    class = "ckdata_snapshot_dir_unwritable"
  )
  expect_error(
    collect_using_snapshot(
      fixture$query,
      dir = file.path(dir, "missing", "deeper")
    ),
    class = "ckdata_snapshot_dir_unwritable"
  )
  expect_length(fixture$calls$queries, 1L)
})

test_that("a snapshot folder that is a file, or under one, fails before the query", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  file <- withr::local_tempfile(lines = "invented")
  for (dir in c(file, file.path(file, "snapshots"))) {
    expect_error(
      collect_using_snapshot(fixture$query, dir = dir),
      class = "ckdata_snapshot_dir_unwritable"
    )
  }
  expect_identical(readLines(file), "invented")
  expect_length(fixture$calls$queries, 0L)
})

test_that("failed queries return stale rows with a warning or propagate without a snapshot", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1:2))
  dir <- withr::local_tempdir()
  previous <- collect_using_snapshot(fixture$query, dir = dir)
  DBI::dbExecute(fixture$source, "DROP TABLE t")
  warning <- expect_warning(
    stale <- collect_using_snapshot(fixture$query, refresh = TRUE, dir = dir),
    class = "ckdata_snapshot_stale"
  )
  expect_identical(stale, previous)
  expect_s3_class(warning$parent, "error")
  empty <- withr::local_tempdir()
  failure <- expect_error(collect_using_snapshot(fixture$query, dir = empty))
  expect_identical(class(failure), class(warning$parent))
  expect_length(fixture$calls$queries, 3L)
  expect_length(list.files(empty), 0L)
})

test_that("unreadable files warn and refetch rather than returning broken data", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  first <- collect_using_snapshot(fixture$query, dir = dir)
  path <- list.files(dir, full.names = TRUE)
  writeLines("invented invalid parquet", path)
  expect_warning(
    second <- collect_using_snapshot(fixture$query, dir = dir),
    class = "ckdata_snapshot_refetched"
  )
  expect_identical(second, first)
  expect_length(fixture$calls$queries, 2L)
})

test_that("an unreadable existing frozen copy is preserved without another query", {
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  collect_using_snapshot(
    fixture$query,
    freshness = "never",
    name = "baseline",
    dir = dir
  )
  path <- list.files(dir, full.names = TRUE)
  contents <- charToRaw("invented unreadable snapshot\n")
  writeBin(contents, path)
  expect_error(
    collect_using_snapshot(
      fixture$query,
      freshness = "never",
      name = "baseline",
      dir = dir
    ),
    class = "ckdata_snapshot_unreadable"
  )
  expect_identical(readBin(path, "raw", n = length(contents) + 1L), contents)
  expect_length(fixture$calls$queries, 1L)
})

test_that("invalid names and contradictory arguments fail before execution", {
  local_snapshot_policy()
  fixture <- local_snapshot_tbl(data.frame(x = 1L))
  dir <- withr::local_tempdir()
  for (name in list(NA, 1, "", "../baseline", "folder/file")) {
    expect_error(
      collect_using_snapshot(
        fixture$query,
        freshness = "never",
        name = name,
        dir = dir
      )
    )
  }
  expect_error(
    collect_using_snapshot(
      fixture$query,
      freshness = "never",
      refresh = TRUE,
      dir = dir
    ),
    class = "rlang_error"
  )
  expect_error(
    collect_using_snapshot(fixture$query, name = "baseline", dir = dir),
    class = "rlang_error"
  )
  expect_length(fixture$calls$queries, 0L)
})

test_that("Parquet snapshots retain original Arrow precision and typed empty schemas", {
  fixture <- local_native_connection()
  table <- arrow::Table$create(
    big = arrow::Array$create(c(
      "-9223372036854775808",
      "9007199254740993",
      NA
    ))$cast(arrow::int64()),
    decimal = arrow::Array$create(c(
      "12345678901234567890.1234",
      "0.0001",
      NA
    ))$cast(arrow::decimal128(38, 4)),
    nested = arrow::Array$create(
      list(c("1.10", NA), character(), NULL),
      type = arrow::list_of(arrow::utf8())
    )$cast(arrow::list_of(arrow::decimal128(20, 2)))
  )
  testthat::local_mocked_bindings(
    dbGetQueryArrow = function(...) nanoarrow::as_nanoarrow_array_stream(table),
    .package = "DBI"
  )
  query <- dplyr::tbl(fixture$con, "invented", vars = names(table))
  for (empty in c(FALSE, TRUE)) {
    if (empty) {
      table <- table$Slice(0, 0)
    }
    dir <- withr::local_tempdir()
    first <- collect_using_snapshot(query, freshness = "never", dir = dir)
    saved <- arrow::read_parquet(
      list.files(dir, full.names = TRUE),
      as_data_frame = FALSE
    )
    expect_true(table$schema$Equals(saved$schema, check_metadata = FALSE))
    for (name in names(table)) {
      expect_true(table[[name]]$Equals(saved[[name]]))
    }
    expect_identical(
      collect_using_snapshot(query, freshness = "never", dir = dir),
      first
    )
  }
})

test_that("frozen copies with one name never mix distinct SQL or source contexts", {
  fixture <- local_snapshot_tbl(data.frame(x = 1:2))
  dir <- withr::local_tempdir()
  query <- fixture$query
  first <- collect_using_snapshot(
    query,
    freshness = "never",
    name = "baseline",
    dir = dir
  )
  selected <- dplyr::filter(query, x == 2L)
  expect_identical(
    collect_using_snapshot(
      selected,
      freshness = "never",
      name = "baseline",
      dir = dir
    )$x,
    2L
  )
  expect_identical(
    collect_using_snapshot(
      query,
      freshness = "never",
      name = "baseline",
      dir = dir,
      source = list(tenant = "another")
    ),
    first
  )
  expect_length(fixture$calls$queries, 3L)
  expect_length(
    list.files(dir, pattern = "^frozen-baseline-.*[.]parquet$"),
    3L
  )
})
