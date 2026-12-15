#' Collect a query, reusing a Parquet snapshot while it is fresh
#'
#' Runs the query and saves its result as Parquet. Later calls return that
#' snapshot until `freshness` says it is stale, then run the query again.
#' `freshness = "never"` freezes the result: it is taken once and returned
#' unchanged from then on. `freshness = "always"`, or no freshness set
#' anywhere, fetches and saves nothing. Files contain the Arrow result before
#' conversion to R, preserving its types.
#'
#' @param query A lazy dbplyr query.
#' @param freshness How long a snapshot stays in use: [daily_at()],
#'   [freshness_check()], a revision-checking function, `"never"` for a frozen
#'   copy, or `"always"` to fetch every time and save nothing. NULL inherits
#'   the table's policy, then the connection's, then `ckdata.freshness`.
#'   Without any policy the result is fetched and not saved, with a warning.
#' @param refresh Run the query again and replace the snapshot. Invalid for a
#'   frozen copy.
#' @param name A filename-safe label for a frozen copy, such as `"baseline"`,
#'   so one query can have several.
#' @param dir The snapshot folder. Defaults to `ckdata.snapshot_dir`, then to
#'   `ckdata-snapshots` in the current directory.
#' @param source Named list describing the source and access context. Required
#'   for other DBI drivers, which do not expose a complete source identity:
#'   include database/namespace, principal/role, tenant and any session
#'   settings affecting visibility or results. Never include credentials.
#' @return A tibble with the current query's grouping.
#' @details
#' Identity includes exact rendered SQL, source/access context and column-policy
#' settings. dbplyr embeds query values in SQL; queries are not canonicalized.
#' A name supplements this identity, so unrelated queries never share a frozen
#' copy. On a ckdata connection the access context names the AWS role, not the
#' person signed in to it, so people with the same access reuse each other's
#' snapshots. Lake column-policy rules apply only to ckdata connections.
#'
#' Taking a new frozen copy always reports its path. A frozen copy is found
#' only in its folder: a script run from another working directory, such as a
#' report rendered in its own folder, takes its own unless `dir` or
#' `ckdata.snapshot_dir` points both at one place.
#'
#' ckdata creates the default `ckdata-snapshots` folder with a `.gitignore`
#' that excludes its contents, because snapshots hold the data itself. A
#' folder you choose is left as it is. Snapshots are never deleted
#' automatically, and they can be read offline; they do not enforce source
#' authorization.
#'
#' A folder that cannot be written fails before the query runs. A failed save
#' after a successful query returns the fetched data with a warning. A failed
#' query or revision check returns an available snapshot with a stale-data
#' warning; without one, a query failure propagates. A failed revision check
#' without a snapshot warns and fetches without a reusable revision marker.
#' An existing frozen copy that cannot be read raises an error and is
#' preserved; repair it or choose another name or folder. Any other unreadable
#' snapshot warns and is fetched again.
#'
#' Writes publish complete Parquet files atomically. Concurrent misses may run
#' duplicate queries. Snapshots keep the last successful publication; frozen
#' copies retain and return the first. Ordinary [dplyr::collect()] always uses
#' its normal query path.
#'
#' An environment where a snapshot could not be kept can turn this function
#' off with `CKDATA_SNAPSHOTS=false`. See [ckdata_options].
#' @export
collect_using_snapshot <- function(
  query,
  freshness = NULL,
  refresh = FALSE,
  name = NULL,
  dir = NULL,
  source = NULL
) {
  if (!ckdata_snapshots()) {
    rlang::abort(
      "`collect_using_snapshot()` is off in this environment: each study run starts from an empty container, so a snapshot cannot be kept or reused.",
      class = "ckdata_snapshots_off"
    )
  }
  rlang::check_bool(refresh)
  name <- snapshot_name(name)
  con <- dbplyr::remote_con(query)
  policy <- resolve_freshness(query, con, freshness)
  frozen <- identical(policy, "never")
  if (!rlang::is_null(name) && !frozen) {
    rlang::abort(
      "ckdata: `name` labels a frozen snapshot, and this call's freshness is not \"never\""
    )
  }
  if (frozen && refresh) {
    rlang::abort(
      "ckdata: a frozen snapshot is never refreshed, so `refresh = TRUE` contradicts its \"never\" freshness"
    )
  }
  column_policy <- NULL
  if (inherits(con, "CkConnection")) {
    query <- apply_column_policy(query)
    column_policy <- list(mode = ckdata_mode(), allow = ckdata_allow())
  }
  context <- snapshot_source(con, source)
  sql <- as.character(dbplyr::remote_query(query))
  fetch <- function() arrow::as_arrow_table(DBI::dbGetQueryArrow(con, sql))
  if (rlang::is_null(policy) || identical(policy, "always")) {
    if (rlang::is_null(policy)) {
      warn_no_freshness()
    }
    return(snapshot_frame(fetch(), query))
  }
  key <- digest::digest(
    list(
      version = 3L,
      sql = sql,
      source = context,
      mode = column_policy$mode,
      allow = column_policy$allow
    ),
    algo = "sha256"
  )
  chosen <- dir %||% getOption("ckdata.snapshot_dir")
  path <- snapshot_path(chosen %||% "ckdata-snapshots", frozen, name, key)
  existing <- read_snapshot(path, key, frozen)
  revision <- if (!frozen) {
    read_source_revision(
      policy,
      con,
      context,
      if (refresh) NULL else existing,
      path
    )
  }
  if (inherits(revision, "ckdata_stale")) {
    return(snapshot_frame(existing$table, query))
  }
  fresh <- !refresh &&
    snapshot_is_fresh(existing, policy, revision, snapshot_now())
  if (!rlang::is_null(existing) && (frozen || fresh)) {
    if (ckdata_verbose()) {
      rlang::inform(paste0("ckdata: reading snapshot from ", path))
    }
    return(snapshot_frame(existing$table, query))
  }
  check_snapshot_dir(fs::path_dir(path))
  fetched_at <- snapshot_now()
  table <- rlang::try_fetch(
    fetch(),
    error = function(cnd) {
      if (rlang::is_null(existing)) {
        rlang::cnd_signal(cnd)
      }
      warn_stale(existing, path, cnd)
      NULL
    }
  )
  if (rlang::is_null(table)) {
    return(snapshot_frame(existing$table, query))
  }
  winner <- rlang::try_fetch(
    write_snapshot(
      table,
      path,
      key,
      frozen,
      fetched_at,
      revision,
      owned = rlang::is_null(chosen)
    ),
    error = function(cnd) {
      if (inherits(cnd, "ckdata_snapshot_unreadable")) {
        rlang::cnd_signal(cnd)
      }
      rlang::warn(
        paste0(
          "ckdata: fetched fresh data, but it was not saved to ",
          path,
          ": ",
          conditionMessage(cnd)
        ),
        class = "ckdata_snapshot_save_failed",
        parent = cnd
      )
      NULL
    }
  )
  snapshot_frame(winner %||% table, query)
}

warn_no_freshness <- function() {
  rlang::warn(
    "ckdata: no freshness is set for this call, its tables, its connection or `ckdata.freshness`, so the result came straight from the source and was not saved.",
    class = "ckdata_no_freshness",
    .frequency = "once",
    .frequency_id = "ckdata_no_freshness"
  )
}

snapshot_name <- function(name) {
  if (rlang::is_null(name)) {
    return(NULL)
  }
  name <- single_string(name, "name")
  if (!grepl("^[A-Za-z0-9][A-Za-z0-9._-]*$", name)) {
    rlang::abort(
      "ckdata: a snapshot name must start with a letter or digit and contain only letters, digits, '.', '_' or '-'"
    )
  }
  name
}

snapshot_path <- function(dir, frozen, name, key) {
  dir <- fs::path_abs(single_string(dir, "dir"))
  prefix <- if (frozen) {
    paste0("frozen-", if (!rlang::is_null(name)) paste0(name, "-"))
  } else {
    "snapshot-"
  }
  fs::path(dir, paste0(prefix, key, ".parquet"))
}

# A missing folder is created on save, so the nearest path that exists decides.
check_snapshot_dir <- function(dir) {
  nearest <- dir
  while (!fs::file_exists(nearest) && fs::path_dir(nearest) != nearest) {
    nearest <- fs::path_dir(nearest)
  }
  if (!dir.exists(nearest) || !fs::file_access(nearest, "write")) {
    rlang::abort(
      paste0(
        "ckdata cannot save the snapshot: ",
        nearest,
        " is not a writable folder."
      ),
      class = "ckdata_snapshot_dir_unwritable"
    )
  }
}

snapshot_now <- function() Sys.time()

# The session name of an assumed role carries the person's sign-in. Access
# belongs to the role, so the role alone identifies whose snapshot this is.
access_role <- function(arn) {
  sub("^(arn:[^:]+:sts::[^:]*:assumed-role/[^/]+)/.*$", "\\1", arn)
}

snapshot_source <- function(con, source) {
  if (
    !rlang::is_null(source) && !(rlang::is_named2(source) && is.list(source))
  ) {
    rlang::abort(
      "ckdata: `source` must be a named list identifying the source and access context"
    )
  }
  if (!inherits(con, "CkConnection") && rlang::is_null(source)) {
    rlang::abort(
      "ckdata: supply `source` with the database/namespace and access context for this DBI driver; dbGetInfo() alone does not identify its data reliably"
    )
  }
  info <- DBI::dbGetInfo(con)
  fields <- c(
    "account",
    "arn",
    "region",
    "workgroup",
    "schema",
    "dbname",
    "host",
    "port",
    "username"
  )
  context <- info[intersect(fields, names(info))]
  principal <- intersect(c("arn", "username"), names(context))
  context[principal] <- purrr::map(context[principal], function(value) {
    if (rlang::is_string(value)) access_role(value) else value
  })
  list(driver = class(con), context = context, source = source)
}

read_snapshot <- function(path, key, frozen) {
  if (!fs::file_exists(path)) {
    return(NULL)
  }
  rlang::try_fetch(
    {
      table <- arrow::read_parquet(path, as_data_frame = FALSE)
      metadata <- table$schema$metadata[["ckdata.snapshot"]]
      if (rlang::is_null(metadata)) {
        rlang::abort("missing ckdata snapshot metadata")
      }
      info <- jsonlite::fromJSON(metadata)
      if (
        !identical(info$key, key) ||
          !identical(info$frozen, frozen) ||
          !is.numeric(info$fetched_at) ||
          length(info$fetched_at) != 1L ||
          !is.finite(info$fetched_at)
      ) {
        rlang::abort("snapshot identity or retrieval time does not match")
      }
      list(table = table, info = info)
    },
    error = function(cnd) {
      # Another process may have removed a file between lookup and opening it.
      if (fs::file_exists(path)) {
        if (frozen) {
          rlang::abort(
            paste0(
              "ckdata: existing frozen snapshot could not be read and was not replaced: ",
              path
            ),
            class = "ckdata_snapshot_unreadable",
            parent = cnd
          )
        }
        rlang::warn(
          paste0(
            "ckdata: could not read snapshot; fetching again: ",
            conditionMessage(cnd)
          ),
          class = "ckdata_snapshot_refetched",
          parent = cnd
        )
      }
      NULL
    }
  )
}

read_source_revision <- function(policy, con, context, existing, path) {
  if (!inherits(policy, "ckdata_revision") && !is.function(policy)) {
    return(NULL)
  }
  rlang::try_fetch(
    source_revision(policy, con, context),
    error = function(cnd) {
      if (!rlang::is_null(existing)) {
        warn_stale(existing, path, cnd)
        return(structure(list(), class = "ckdata_stale"))
      }
      rlang::warn(
        paste0(
          "ckdata: could not check source freshness; fetching without a revision marker: ",
          conditionMessage(cnd)
        ),
        class = "ckdata_freshness_failed",
        parent = cnd
      )
      NULL
    }
  )
}

warn_stale <- function(existing, path, cnd) {
  age <- max(0, round(as.numeric(snapshot_now()) - existing$info$fetched_at))
  rlang::warn(
    paste0(
      "ckdata: refresh failed; returning stale snapshot (",
      age,
      " seconds old) from ",
      path,
      ": ",
      conditionMessage(cnd)
    ),
    class = "ckdata_snapshot_stale",
    parent = cnd
  )
}

# Returns another writer's table when it froze this snapshot first.
write_snapshot <- function(
  table,
  path,
  key,
  frozen,
  fetched_at,
  revision,
  owned
) {
  folder <- fs::path_dir(path)
  if (!fs::dir_exists(folder)) {
    fs::dir_create(folder)
    if (owned) {
      writeLines("*", fs::path(folder, ".gitignore"))
    }
  }
  temporary <- fs::file_temp(
    pattern = ".ckdata-",
    tmp_dir = folder,
    ext = ".parquet"
  )
  withr::defer(unlink(temporary))
  metadata <- table$schema$metadata
  metadata[["ckdata.snapshot"]] <- jsonlite::toJSON(
    list(
      key = key,
      frozen = frozen,
      fetched_at = as.numeric(fetched_at),
      revision = revision
    ),
    auto_unbox = TRUE,
    null = "null",
    digits = NA
  )
  table <- table$ReplaceSchemaMetadata(metadata)
  arrow::write_parquet(table, temporary)
  if (frozen) {
    # A hard link publishes the complete sibling file without replacing an
    # existing frozen snapshot. The filesystem arbitrates concurrent writers.
    return(rlang::try_fetch(
      {
        fs::link_create(temporary, path, symbolic = FALSE)
        rlang::inform(paste0("ckdata: froze a new snapshot at ", path))
        NULL
      },
      error = function(cnd) {
        winner <- read_snapshot(path, key, frozen)
        if (rlang::is_null(winner)) {
          rlang::cnd_signal(cnd)
        }
        winner$table
      }
    ))
  }
  # libuv replaces the destination without first deleting a usable result.
  fs::file_move(temporary, path)
  NULL
}

snapshot_frame <- function(table, query) {
  frame <- tibble::as_tibble(table_frame(table))
  dplyr::grouped_df(frame, intersect(dplyr::group_vars(query), names(frame)))
}
