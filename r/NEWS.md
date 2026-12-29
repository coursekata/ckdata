# ckdata 0.3.0

* Catch `ckdata_query_failed` to inspect a failed Athena query. The condition
  includes the query ID and the execution response. Existing handlers for
  `ckdata_native_error` still catch these failures.
* Failed AWS requests expose service details in the condition's `response`
  when available. Responses can contain SQL, parameter values and
  object paths. Avoid logging the full response.
* Use `lake_check_object()` to check whether the current connection can read
  an S3 object's metadata without downloading the object.
* Windows source builds use Rust's bundled linker when an older GNU linker
  would corrupt thread-local storage in `ckdata.dll`.

# ckdata 0.2.0

* Renames `collect_saved()` to `collect_using_snapshot()`. `freshness` now runs
  from `"always"` through `daily_at()` and `freshness_check()` to `"never"`,
  which freezes the result. `name` replaces `snapshot = "label"`.
* Keeps every snapshot in one folder: `ckdata.snapshot_dir`, or
  `ckdata-snapshots` in the current directory, which ckdata creates with a
  `.gitignore`. `ckdata.saved_dir` is gone, and nothing is saved to the session
  temporary directory.
* A call with no freshness set fetches without saving and warns once per
  session. It used to fetch silently.
* Removes `CKDATA_FRESHNESS_AT` and `CKDATA_FRESHNESS_TZ`. Freshness is set in
  the script, the table or the connection.
* Removes the `CK_DATALAKE_*` variable names. One that is still set without
  its `CKDATA_*` name is an error naming the rename.
* Identifies a snapshot by the AWS role rather than the person signed in to
  it, so people with the same access reuse a shared folder's snapshots.
  Snapshots taken by 0.1.0 are not reused.
* Renames the snapshot warnings to match: `ckdata_snapshot_save_failed`,
  `ckdata_snapshot_stale` and `ckdata_snapshot_refetched` replace
  `ckdata_save_failed`, `ckdata_saved_stale` and `ckdata_saved_unreadable`.
* Reports the path whenever a new frozen snapshot is taken.
* Fails before the query when the snapshot folder cannot be written.
* Adds `CKDATA_SNAPSHOTS` and `CKDATA_LOGIN`, which let an environment turn
  snapshots and browser sign-in off.
* Requires dbplyr 2.6.1, which refuses `Inf` and `-Inf` in a query unless the
  backend says how to write them. ckdata writes them as Athena doubles.

# ckdata 0.1.0

* Adds an Athena DBI backend and dbplyr workflows, including positional query
  parameters and Arrow retrieval.
* Preserves schemas for empty results through the shared Rust and Parquet reader.
* Opens browser SSO sign-in when needed and renews credentials through AWS providers.
* Adds Parquet saved results with freshness policies and named snapshots.
* Remote `median()` and `quantile()` now direct researchers to the explicit
  `approx_median()` and `approx_quantile()` helpers.
