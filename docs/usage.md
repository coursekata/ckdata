# Using ckdata

Complete [installation and configuration](installation.md) first. That guide
also records which parts of the target R and Python interface are available
in the current build.

## Queries in R

`lake_tbl()` creates a lazy dbplyr table. Compose dplyr operations on it, then
call `collect()` to retrieve a tibble. `show_query()` displays the SQL without
executing it. Printing a lazy table previews rows and therefore runs a query.

```r
library(ckdata)
library(dplyr)

query <- lake_tbl("mart_classes") |> count()

show_query(query)
collect(query)
```

`lake_query()` runs SQL directly. Choose Arrow output when you need the original
types and precision:

```r
lake_query("SELECT 1 AS example")
lake_query("SELECT 1 AS example", as = "arrow")
```

The managed helpers apply the existing column-policy heuristics when configured.
They do not establish arbitrary SQL provenance or replace AWS access controls.
See `?ckdata::ckdata_options` for explore, audit and publish modes.

### DBI and dbplyr

Use `DBI::dbConnect(ckdata::ckdata(), ...)` for an explicit connection, then
ordinary read-side DBI methods or `dplyr::tbl(con, "my_table")`. Close it with
`DBI::dbDisconnect(con)`.

The backend supports reading, metadata, quoting, cursor fetching and parameter
binding. Writes, transactions and remote materialization are outside its scope.
For small local lookup frames, use `dbplyr::copy_inline(con, lookup)` or
`left_join(..., copy = "inline")`. These embed values into the SELECT query
without creating a remote table. Keep inline inputs small. Inline double columns
preserve signed infinity; NaN becomes SQL NULL, as in dbplyr projections.

Remote `median()` and `quantile()` require an explicit choice of
`approx_median()` or `approx_quantile()`.

### Query parameters

Use positional `?` placeholders with Athena's native parameter API:

```r
DBI::dbGetQuery(con, "SELECT ? AS value", params = list("O'Brien"))
```

Alternatively, prepare with `dbSendQuery()`, bind with `dbBind()` and fetch with
`dbFetch()`. Clear the result with `dbClearResult()` when finished. Unnamed lists
and data frame columns bind by position. Equal-length vectors execute one query
per row and concatenate the results; rebinding replaces the previous result.
Zero-length vectors return a typed empty result. Timeouts apply per execution.

Bindings support logical, integer, double, character, factor, exact `integer64`,
Date, POSIXt, difftime, and lists of raw vectors/NULL for binary values. Factors
convert to character with a warning. Temporal predicates can bind difftime as
TIME, though Athena UNLOAD cannot return TIME columns.

## Snapshots

`collect()` always retrieves a result. `collect_using_snapshot()` also saves the original Arrow result as Parquet, and reuses it for as long as its freshness allows:

```r
collect_using_snapshot(
  query,
  freshness = daily_at("07:00", tz = "America/Los_Angeles")
)
```

Freshness says how long a snapshot stays in use:

| `freshness` | What a call does |
|---|---|
| `"always"` | Fetches every time and saves nothing. |
| `daily_at("07:00", tz = ...)` | Reuses the snapshot until the next 07:00 in that timezone. |
| `freshness_check(function(con) ..., every = 300)` | Reuses the snapshot until the source reports a new revision. |
| `"never"` | Takes the snapshot once and returns it unchanged from then on. |

A daily schedule assumes the source has refreshed by that local time. It follows daylight saving time; it does not verify that a build completed. A revision check returns one string naming the completed build, and `every` controls how long that check is reused. Neither runs in the background.

Freshness takes precedence in this order:

1. The `collect_using_snapshot()` argument.
2. The source table's `lake_tbl(..., freshness = ...)` setting.
3. The connection's `DBI::dbConnect(..., freshness = ...)` setting.
4. The R option `ckdata.freshness`.

With none of them set, the result is fetched and not saved, and a warning says so once per session. `refresh = TRUE` replaces a snapshot now. When joined tables have conflicting policies, choose one explicitly in `collect_using_snapshot()`.

### Frozen snapshots

```r
collect_using_snapshot(query, freshness = "never", name = "baseline")
```

A frozen snapshot is taken on the first call and returned unchanged on every later one, so an analysis keeps reading the same rows after the lake rebuilds. `name` is an optional label that lets one query have several frozen copies. Taking a new frozen copy always prints its path. `refresh = TRUE` is invalid; choose a new name or folder to take another. An unreadable existing frozen snapshot raises an error and is preserved.

`options(ckdata.freshness = "never")` at the top of a script freezes every snapshot the script takes.

### Where snapshots are kept

Snapshots go to the `dir` argument, then `options(ckdata.snapshot_dir = "path")`, then a `ckdata-snapshots` folder in the current directory. ckdata creates that default folder with a `.gitignore` that excludes its contents, because a snapshot holds the data itself. A folder you choose is left as it is. Snapshots are never deleted automatically.

A snapshot is found only in its folder. A script run from another working directory, such as a report rendered in its own folder, takes a new one unless `dir` or `ckdata.snapshot_dir` points both at the same place.

### Settings belong in the script

Freshness, the snapshot folder and the schema decide which data a script reads. Set them at the top of the script that depends on them, so a reader or another machine gets the same result:

```r
options(
  ckdata.schema = "your-database",
  ckdata.freshness = daily_at("07:00", tz = "America/Los_Angeles")
)
```

No environment variable sets freshness or the snapshot folder. `CKDATA_SCHEMA` exists for environments that enforce a database.

### Files and failures

Snapshots are ordinary Parquet files, readable offline without a connection authorization check or package-managed encryption. A folder that cannot be written fails before the query runs. A save that fails after the query warns and returns the fresh result. Refresh failures warn and return an available stale snapshot; without one, the query error propagates.

A snapshot is identified by the exact SQL and the source and access context, plus the applicable managed column policy for ckdata connections. On a ckdata connection the access context names the AWS role, not the person signed in to it, so people with the same access reuse each other's snapshots in a shared folder. Other DBI backends require an explicit named `source` context; see `?collect_using_snapshot`. Concurrent callers can both fetch; each writes a complete temporary sibling file before publishing. A refreshing snapshot replaces the previous file, so the last publication wins. A frozen snapshot publishes without replacement and returns the first published result. No lock service is used.

An environment that starts every run empty, such as a research container, turns the function off with `CKDATA_SNAPSHOTS=false`. A call there fails before querying instead of taking a snapshot nobody can reuse.

## Queries in Python

The public command names match R. `lake_tbl()` returns an ordinary Ibis table;
Ibis builds the query and ckdata's Rust core executes it:

```python
import ckdata
import ibis

classes = ckdata.lake_tbl("mart_classes")
query = classes.aggregate(n=classes.count())
ckdata.show_query(query)
table = ckdata.collect(query)

# Filter, select or join before downloading; small lookups stay inline.
lookup = ibis.memtable({"example_id": [1, 2], "label": ["first", "second"]})
direct = ckdata.lake_query("SELECT 1 AS example")
```

`collect()` returns a PyArrow Table. Ibis's native `to_pyarrow()` and
`execute()` also use the shared reader; `execute()` returns pandas with Arrow
dtypes. For an explicit connection, use `with ckdata.connect(...) as con:` and
`con.table(...)`, `con.list_tables()`, `con.list_fields(table)` or
`lake_query(sql, con=con)`. Discovery uses catalog metadata rather than row queries.

```python
import pandas as pd
import polars as pl
import duckdb

frame = table.to_pandas(types_mapper=pd.ArrowDtype)
polars_frame = pl.from_arrow(table)
local_query = duckdb.from_arrow(table)
```

Keep Arrow dtypes when exact integers or decimals matter. Ordinary pandas
conversion can turn nullable integers into floating point. Arrow retains nested
arrays, maps and structs; each dataframe library has its own representations.

Pass positional scalar values to `lake_query(sql, params=[...])`. Strings,
booleans, signed 64-bit integers, floats, Decimal, bytes, dates, datetimes and
times use Athena's native parameter API. A timezone-aware datetime is converted
to UTC. Python `None` is SQL NULL; cast it explicitly when its output type cannot
be inferred. Ibis parameters use a mapping, for example
`collect(query, params={parameter: value})`. `timeout` is in seconds; interrupting
collection requests cancellation and waits for the core's stop result.

### Python snapshots and column modes

```python
ckdata.configure(freshness=ckdata.daily_at("07:00", "America/Los_Angeles"))
table = ckdata.collect_using_snapshot(query)
baseline = ckdata.collect_using_snapshot(query, freshness="never", name="baseline")
```

Freshness follows the same collection → table → connection → application precedence as R, with the same values: `"always"`, `daily_at()`, `freshness_check(check, every=300)` and `"never"`. `refresh=True` replaces a snapshot now. Ordinary `collect()` always fetches. Snapshots go to `dir`, then `configure(snapshot_dir=...)`, then `ckdata-snapshots` in the working directory. With snapshots off, through `CKDATA_SNAPSHOTS=false` or `configure(snapshots=False)`, the call raises `SnapshotsOffError`. Failure and concurrent-publication behavior follows [Snapshots](#snapshots). Other Ibis backends require an explicit `source` mapping identifying the database/namespace and access context. R and Python each find only their own snapshots: the two build a query's identity differently.

`configure(mode="audit")` warns about deprecated or staging/intermediate
columns. `mode="publish"` additionally removes identifiable flagged outputs;
`allow={"table": ["column"]}` retains explicit exceptions. The default
`mode="explore"` bypasses checks. These match R's heuristics: aliases and derived
outputs can warn without being removed, and direct `lake_query()` SQL bypasses
column checks. Both packages modify their native lazy queries; Rust handles
execution without depending on dbplyr or Ibis.

## AWS responses and failed queries

When Athena reports a failed execution, catch `ckdata_query_failed` in R or `ckdata.QueryFailed` in Python. The same errors also reach handlers for `ckdata_native_error` and `ckdata.CkDataError`. The error's `query_id` identifies the failed execution, including a follow-up query to recover an empty result's schema.

Read the SDK's nested fields directly. In R, `err$response$QueryExecution$Status$AthenaError$ErrorType` gives the numeric error type. In Python, use `err.response["QueryExecution"]["Status"].get("AthenaError", {}).get("ErrorType")`. Athena can omit the entire `AthenaError` block. The status can also contain a separate `StateChangeReason`. When the block exists, the SDK defaults an omitted `Retryable` flag to false.

A failed AWS request can include a service code. Use `err$response$Error$Code` in R or `(getattr(err, "response", None) or {}).get("Error", {}).get("Code")` in Python. Either the response or the code can be absent. Use the code or execution status to decide how to handle a failure. The displayed reason comes from `StateChangeReason` when available, then `AthenaError.ErrorMessage`.

Rust keeps the final Athena execution response on a successful query result. R and Python return the data in their usual formats and expose response details on errors. A rejected execution can include its response when the query ID and workgroup match. If a status request fails and ckdata attempts to stop the query, the error carries the original failure. Check `cancellation` separately for the stop outcome.

These are SDK values. Request IDs appear under `ResponseMetadata` when available. Timestamps use seconds since the Unix epoch. R represents integer values outside the exact range of doubles as decimal strings.

Responses can include SQL, execution parameters, and object paths. Avoid logging or sharing the full object. Credentials and signed authentication diagnostics stay out of the language bindings.

## Types, empty results and ordering

Athena writes results as Parquet through UNLOAD. Empty results retain their
schema. When Athena produces no files, ckdata runs an additional schema-only
query to recover the Parquet schema. It does this only for fileless results.

Arrow output retains full precision and nested types. R tibble output uses
Arrow's conversions, with BIGINT consistently represented as
`bit64::integer64`. R and bit64 reserve their minimum integer values for NA;
R numeric conversions can also lose decimal or timestamp precision. See
`?ckdata::ckdata_types` for the type reference.

Typed missing R literals in dbplyr projections retain their column types,
including for empty results. SQL determines types inside expressions such as
`id + NA`. Raw SQL must follow Athena's UNLOAD output rules: alias expressions
(`SELECT 1 AS example`) and cast standalone NULL outputs
(`SELECT CAST(NULL AS VARCHAR) AS example`). Athena rejects duplicate output
names and unsupported UNLOAD types. ckdata does not rewrite these outputs.

UNLOAD writes files in parallel and does not guarantee combined row order, even
with SQL `ORDER BY`. Sort after retrieval when order matters, for example
`collect(query) |> arrange(column)` in R.

## Sessions and parallel work

AWS providers renew temporary credentials, including additional assumed roles,
while their source permits. Interactive SSO reauthentication opens AWS CLI's
browser flow when necessary; `login = FALSE` disables that interaction. A
running request resumes in the same native job after sign-in, without creating
another query. Permission denials stop immediately and never select another
identity. Call `lake_disconnect()` before changing connection settings; existing
lazy queries retain their original connection.

For parallel R work, use fresh sessions or PSOCK workers and connect inside each
worker. Forking after ckdata's native runtime starts cannot safely inherit the
worker and is rejected.
For Python multiprocessing, use the `spawn` context and connect inside each
worker. Explicit connections can be used by separate threads; each operation
owns its cancellation and sign-in state.
