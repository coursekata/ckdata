"""Parquet snapshots with atomic publication and explicit freshness."""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import sys
import tempfile
import time
import warnings
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

import pyarrow as pa
import pyarrow.parquet as pq

from ._errors import (
    SnapshotError,
    SnapshotsOffError,
    SnapshotWarning,
    StaleSnapshotWarning,
)
from ._freshness import is_fresh, resolve_freshness, source_revision
from ._settings import boolean, current_options, snapshots_enabled

_METADATA = b"ckdata.snapshot"
_DEFAULT_DIRECTORY = "ckdata-snapshots"
_ASSUMED_ROLE = re.compile(r"(arn:[^:]*:sts::[^:]*:assumed-role/[^/]+)/.+")
_no_freshness_warned = False


@dataclass
class _Snapshot:
    table: pa.Table
    info: dict


def _json(value) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def _source_context(backend, source):
    from ._ibis import Backend

    if source is not None and not isinstance(source, Mapping):
        raise TypeError(
            "source must be a mapping identifying the database/namespace and access context"
        )
    if isinstance(backend, Backend):
        context = dict(backend.connection.info)
        # The session name of an assumed role is a person's sign-in; the role is the access.
        role = _ASSUMED_ROLE.fullmatch(context.get("arn") or "")
        if role is not None:
            context["arn"] = role.group(1)
    elif source is None:
        raise ValueError(
            "supply source with the database/namespace and access context for this Ibis backend"
        )
    else:
        context = None
    result = {
        "driver": f"{type(backend).__module__}.{type(backend).__qualname__}",
        "context": context,
        "source": None if source is None else dict(source),
    }
    _json(result)  # Reject unsupported or ambiguous identity values before any query.
    return result


def _snapshot_name(name) -> str | None:
    if name is None:
        return None
    if not isinstance(name, str) or not re.fullmatch(
        r"[A-Za-z0-9][A-Za-z0-9._-]*", name
    ):
        raise ValueError(
            "name must start with a letter or digit and contain only letters, "
            "digits, '.', '_' or '-'"
        )
    return name


def _snapshot_directory(directory) -> tuple[Path, bool]:
    """The snapshot folder, and whether it is ckdata's own default."""
    if directory is None:
        directory = current_options().get("snapshot_dir")
    if directory is None:
        return Path.cwd() / _DEFAULT_DIRECTORY, True
    if not str(directory):
        raise ValueError("the snapshot folder is an empty path")
    return Path(directory).absolute(), False


def _snapshot_path(directory: Path, frozen: bool, name: str | None, key: str) -> Path:
    prefix = "frozen-" + (f"{name}-" if name else "") if frozen else "snapshot-"
    return directory / f"{prefix}{key}.parquet"


def _require_writable(directory: Path) -> None:
    nearest = directory
    while not nearest.exists() and nearest.parent != nearest:
        nearest = nearest.parent
    if not nearest.is_dir() or not os.access(nearest, os.W_OK):
        raise PermissionError(
            f"ckdata cannot save the snapshot: {nearest} is not a writable folder."
        )


def _create_default_directory(directory: Path) -> None:
    try:
        directory.mkdir(parents=True)
    except FileExistsError:
        return
    (directory / ".gitignore").write_text("*\n")


def _report_reuse(path: Path) -> None:
    if current_options().get("verbose", False):
        print(f"ckdata: reading snapshot from {path}", file=sys.stderr)


def _warn_no_freshness() -> None:
    global _no_freshness_warned
    if _no_freshness_warned:
        return
    _no_freshness_warned = True
    warnings.warn(
        "No freshness is set for this call, its tables, its connection or "
        "configure(freshness=...), so the result came straight from the source "
        "and was not saved.",
        SnapshotWarning,
        stacklevel=3,
    )


def _read_snapshot(path: Path, key: str, frozen: bool) -> _Snapshot | None:
    if not path.exists():
        return None
    try:
        table = pq.ParquetFile(path).read()
        metadata = dict(table.schema.metadata or {})
        info = json.loads(metadata.pop(_METADATA))
        if not isinstance(info, dict):
            raise TypeError("snapshot metadata must be an object")
        stamp = info.get("fetched_at")
        if (
            info.get("key") != key
            or info.get("frozen") is not frozen
            or isinstance(stamp, bool)
            or not isinstance(stamp, (int, float))
            or not math.isfinite(stamp)
        ):
            raise ValueError("snapshot identity or retrieval time does not match")
        return _Snapshot(table.replace_schema_metadata(metadata or None), info)
    except (OSError, ValueError, TypeError, KeyError, pa.ArrowException) as error:
        if not path.exists():
            return None
        if frozen:
            raise SnapshotError(
                f"Existing frozen snapshot could not be read and was not replaced: {path}"
            ) from error
        warnings.warn(
            f"Could not read snapshot; fetching again: {error}",
            SnapshotWarning,
            stacklevel=3,
        )
        return None


def _warn_stale(existing: _Snapshot, path: Path, error: Exception) -> None:
    age = max(0, round(time.time() - existing.info["fetched_at"]))
    warnings.warn(
        f"Refresh failed; returning the stale snapshot ({age} seconds old) from {path}: {error}",
        StaleSnapshotWarning,
        stacklevel=3,
    )


def _write_snapshot(table, path, key, frozen, fetched_at, revision):
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=".ckdata-", suffix=".parquet", dir=path.parent
    )
    os.close(descriptor)
    temporary = Path(temporary_name)
    try:
        metadata = dict(table.schema.metadata or {})
        metadata[_METADATA] = _json(
            {
                "key": key,
                "frozen": frozen,
                "fetched_at": fetched_at,
                "revision": revision,
            }
        ).encode()
        pq.write_table(table.replace_schema_metadata(metadata), temporary)
        if not frozen:
            os.replace(temporary, path)
            return table
        try:
            os.link(temporary, path)
        except FileExistsError:
            winner = _read_snapshot(path, key, frozen=True)
            if winner is None:
                raise
            return winner.table
        print(f"ckdata: froze a new snapshot at {path}", file=sys.stderr)
        return table
    finally:
        temporary.unlink(missing_ok=True)


def _revision(policy, connection, context, existing, path):
    try:
        return source_revision(policy, connection, _json(context)), False
    except Exception as error:  # noqa: BLE001 - user callbacks can raise any ordinary exception
        if existing is not None:
            _warn_stale(existing, path, error)
            return None, True
        warnings.warn(
            f"Could not check source freshness; fetching without a reusable revision marker: {error}",
            SnapshotWarning,
            stacklevel=3,
        )
        return None, False


def _fetch_and_save(fetch, existing, path, owned, key, frozen, revision):
    fetched_at = time.time()
    try:
        table = fetch()
    except Exception as error:
        if existing is None:
            raise
        _warn_stale(existing, path, error)
        return existing.table
    try:
        if owned:
            _create_default_directory(path.parent)
        return _write_snapshot(table, path, key, frozen, fetched_at, revision)
    except SnapshotError:
        raise
    except (OSError, ValueError, TypeError, pa.ArrowException) as error:
        warnings.warn(
            f"Fetched fresh data, but it was not saved to {path}: {error}",
            SnapshotWarning,
            stacklevel=3,
        )
        return table


def collect_using_snapshot(
    query,
    freshness=None,
    refresh=False,
    name=None,
    dir=None,
    source=None,
    *,
    params=None,
) -> pa.Table:
    """Collect an Ibis query, reusing a Parquet snapshot while it is fresh.

    freshness overrides the table, connection and configure() policies, in
    that order. daily_at(), freshness_check() or a revision function reuse a
    snapshot until it is stale. "never" freezes one: it is taken once and
    reused from then on, and name keeps two frozen copies of one query apart.
    "always" fetches each time and saves nothing. With no freshness set
    anywhere, the result is fetched, nothing is saved and a warning says so
    once per process.

    Snapshots go to dir, then configure(snapshot_dir=...), then a
    ckdata-snapshots folder under the current directory, which ckdata keeps
    out of Git. A folder that cannot be written fails before the query runs.

    Other Ibis backends require an explicit source mapping with database,
    namespace, principal/role, tenant and session settings affecting results.
    Never include credentials. Exact SQL, source context and column settings
    identify a snapshot; a ckdata connection is identified by its role, so
    people signed in to the same role share snapshots. name supplements that
    identity.

    Refresh failures return an available stale snapshot with a warning. Save
    failures return fresh data with a warning. Unreadable frozen snapshots
    raise an error and are preserved. Files are ordinary Parquet, readable
    offline. Concurrent misses may duplicate queries; a refreshing snapshot
    keeps the last complete file and a frozen one keeps and returns the first.
    """
    from ._ibis import Backend, query_backend

    if not snapshots_enabled():
        raise SnapshotsOffError(
            "collect_using_snapshot() is off in this environment: each study run "
            "starts from an empty container, so a snapshot cannot be kept or reused."
        )
    boolean(refresh)
    name = _snapshot_name(name)
    backend = query_backend(query)
    policy = resolve_freshness(query, backend, freshness)
    frozen = isinstance(policy, str) and policy == "never"
    if frozen and refresh:
        raise ValueError(
            'a frozen snapshot is never refreshed, so refresh=True contradicts its "never" freshness'
        )
    if name is not None and not frozen:
        raise ValueError(
            'name labels a frozen snapshot, and this call\'s freshness is not "never"'
        )
    context = _source_context(backend, source)
    columns = None
    if isinstance(backend, Backend):
        query, sql = backend.prepare(query, params=params)
        settings = current_options()
        columns = {
            "mode": settings.get("mode", "explore"),
            "allow": settings.get("allow", {}),
        }
        fetch = lambda: backend.connection._query(sql)
    else:
        sql = backend.compile(query, params=params)
        fetch = lambda: backend.to_pyarrow(query, params=params)
    if policy is None or isinstance(policy, str) and policy == "always":
        if policy is None:
            _warn_no_freshness()
        return fetch()
    key = hashlib.sha256(
        _json(
            {"version": 3, "sql": sql, "source": context, "columns": columns}
        ).encode()
    ).hexdigest()
    directory, owned = _snapshot_directory(dir)
    path = _snapshot_path(directory, frozen, name, key)
    existing = _read_snapshot(path, key, frozen)
    if frozen and existing is not None:
        _report_reuse(path)
        return existing.table
    revision, stale = (
        (None, False)
        if frozen
        else _revision(
            policy,
            getattr(backend, "connection", backend),
            context,
            None if refresh else existing,
            path,
        )
    )
    if stale:
        return existing.table
    if not refresh and not frozen and is_fresh(existing, policy, revision, time.time()):
        _report_reuse(path)
        return existing.table
    _require_writable(directory)
    return _fetch_and_save(fetch, existing, path, owned, key, frozen, revision)
