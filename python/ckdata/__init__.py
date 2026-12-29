"""Read Amazon Athena through Arrow, with optional lazy Ibis queries."""

from ._connection import (
    Connection,
    _ibis_module,
    connect,
    lake_disconnect,
    lake_query,
    lake_tbl,
)
from ._errors import (
    CkDataError,
    ColumnPolicyError,
    ColumnWarning,
    SignInError,
    SnapshotError,
    SnapshotsOffError,
    SnapshotWarning,
    StaleSnapshotWarning,
)
from ._freshness import daily_at, freshness_check
from ._native import QueryFailed, __version__
from ._native import _arrow_fixture as _arrow_fixture
from ._native import _core_versions as _core_versions
from ._settings import configure, options
from ._snapshot import collect_using_snapshot


def collect(query, *, params=None, timeout=None):
    """Retrieve a lazy Ibis query as a PyArrow Table with its original types."""
    return _ibis_module().collect(query, params=params, timeout=timeout)


def show_query(query, *, params=None) -> None:
    """Print generated SQL without executing a lazy Ibis query."""
    _ibis_module().show_query(query, params=params)


__all__ = [
    "CkDataError",
    "ColumnPolicyError",
    "ColumnWarning",
    "Connection",
    "QueryFailed",
    "SignInError",
    "SnapshotError",
    "SnapshotWarning",
    "SnapshotsOffError",
    "StaleSnapshotWarning",
    "__version__",
    "collect",
    "collect_using_snapshot",
    "configure",
    "connect",
    "daily_at",
    "freshness_check",
    "lake_disconnect",
    "lake_query",
    "lake_tbl",
    "options",
    "show_query",
]
