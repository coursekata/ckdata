"""Snapshot identity, failures and filesystem publication using invented data."""

import os
import sys
import warnings
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from threading import Barrier
from unittest.mock import Mock

import ckdata
import ibis
import pyarrow as pa
import pyarrow.parquet as pq
import pytest
from ckdata import _freshness, _snapshot

DAILY = ckdata.daily_at("00:00", "UTC")

read_only_folders = pytest.mark.skipif(
    sys.platform == "win32" or getattr(os, "geteuid", lambda: 1)() == 0,
    reason="a folder cannot be made read-only for this user",
)


@pytest.fixture
def read_only(tmp_path):
    folder = tmp_path / "read-only"
    folder.mkdir()

    def lock():
        folder.chmod(0o555)
        return folder

    yield lock
    folder.chmod(0o755)


def test_daily_reuse_refresh_and_frozen_copies_preserve_arrow_values(
    connection, tmp_path
):
    query = connection.table("types")
    first = ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    assert ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path).equals(
        first, check_metadata=True
    )
    assert connection._handle.query.call_count == 1
    assert ckdata.collect_using_snapshot(
        query, freshness=DAILY, refresh=True, dir=tmp_path
    ).equals(first)
    assert connection._handle.query.call_count == 2
    frozen = ckdata.collect_using_snapshot(
        query, freshness="never", name="baseline", dir=tmp_path
    )
    assert ckdata.collect_using_snapshot(
        query, freshness="never", name="baseline", dir=tmp_path
    ).equals(frozen)
    assert connection._handle.query.call_count == 3
    table = pq.ParquetFile(next(tmp_path.glob("frozen-baseline-*.parquet"))).read()
    assert table.column("big").type == pa.int64()
    assert table.column("big").to_pylist() == [9007199254740993, None]


@pytest.mark.parametrize("container", [set, frozenset], ids=["set", "frozenset"])
def test_unordered_allowlists_reuse_the_same_snapshot_as_ordered_names(
    connection, query_result, tmp_path, container
):
    query = connection.table("types")
    names = ["item_id", "lrn_type"]
    with ckdata.options(allow={"mart_responses": names}):
        original = ckdata.collect_using_snapshot(
            query, freshness="never", name="baseline", dir=tmp_path
        )
    query_result["reader"] = original.slice(0, 1)
    with ckdata.options(allow={"mart_responses": container(names)}):
        reused = ckdata.collect_using_snapshot(
            query, freshness="never", name="baseline", dir=tmp_path
        )
    assert reused.equals(original, check_metadata=True)
    connection._handle.query.assert_called_once()
    assert len(list(tmp_path.glob("frozen-baseline-*.parquet"))) == 1


def test_crossing_refresh_boundary_fetches_again(connection, tmp_path, monkeypatch):
    clock = [datetime(2026, 11, 10, 14, tzinfo=UTC).timestamp()]
    monkeypatch.setattr(_snapshot.time, "time", lambda: clock[0])
    query = connection.table("types")
    policy = ckdata.daily_at("07:00", "America/Los_Angeles")
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    clock[0] += 3600
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    assert connection._handle.query.call_count == 2


def test_completed_build_revision_reuses_then_refreshes(connection, tmp_path):
    current = ["build-a"]
    policy = ckdata.freshness_check(lambda con: current[0], every=0)
    query = connection.table("types")
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    assert connection._handle.query.call_count == 1
    current[0] = "build-b"
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    assert connection._handle.query.call_count == 2


def test_revision_cache_refreshes_changed_rows_at_expiry(
    connection, query_result, tmp_path, monkeypatch
):
    clock = [0.0]
    monkeypatch.setattr(_freshness.time, "monotonic", lambda: clock[0])
    revision = Mock(side_effect=["build-a", "build-b"])
    policy = ckdata.freshness_check(revision, every=10)
    query = connection.table("types")
    original = ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    changed = original.slice(0, 1)
    query_result["reader"] = changed

    clock[0] = 9.999
    assert ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path).equals(
        original
    )
    revision.assert_called_once()
    connection._handle.query.assert_called_once()

    clock[0] = 10
    assert ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path).equals(
        changed
    )
    assert revision.call_count == 2
    assert connection._handle.query.call_count == 2


def test_query_or_freshness_failure_returns_available_stale_data(connection, tmp_path):
    query = connection.table("types")
    first = ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    connection._handle.query.side_effect = ckdata.CkDataError("synthetic query failure")
    with pytest.warns(ckdata.StaleSnapshotWarning):
        assert ckdata.collect_using_snapshot(
            query, freshness=DAILY, refresh=True, dir=tmp_path
        ).equals(first)
    connection._handle.query.side_effect = None

    def unavailable(con):
        raise RuntimeError("synthetic revision failure")

    before = connection._handle.query.call_count
    with pytest.warns(ckdata.StaleSnapshotWarning):
        assert ckdata.collect_using_snapshot(
            query, freshness=unavailable, dir=tmp_path
        ).equals(first)
    assert connection._handle.query.call_count == before


def test_failure_without_a_snapshot_propagates_and_save_failure_returns_fresh(
    connection, tmp_path, monkeypatch
):
    query = connection.table("types")
    failure = ckdata.CkDataError("synthetic query failure")
    connection._handle.query.side_effect = failure
    with pytest.raises(ckdata.CkDataError) as caught:
        ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    assert caught.value is failure
    connection._handle.query.side_effect = None

    def no_space(*args):
        raise OSError("synthetic disk full")

    monkeypatch.setattr(_snapshot, "_write_snapshot", no_space)
    with pytest.warns(ckdata.SnapshotWarning):
        assert (
            ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path).num_rows
            == 2
        )
    assert not list(tmp_path.glob("*.parquet"))


def test_unreadable_refreshing_snapshot_is_refetched_and_frozen_copy_is_preserved(
    connection, tmp_path
):
    query = connection.table("types")
    ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    refreshing = next(tmp_path.glob("snapshot-*.parquet"))
    refreshing.write_bytes(b"invented corrupt file")
    with pytest.warns(ckdata.SnapshotWarning):
        assert (
            ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path).num_rows
            == 2
        )
    assert connection._handle.query.call_count == 2
    assert pq.ParquetFile(refreshing).metadata.num_rows == 2
    ckdata.collect_using_snapshot(
        query, freshness="never", name="baseline", dir=tmp_path
    )
    frozen = next(tmp_path.glob("frozen-*.parquet"))
    frozen.write_bytes(b"invented corrupt snapshot")
    with pytest.raises(ckdata.SnapshotError):
        ckdata.collect_using_snapshot(
            query, freshness="never", name="baseline", dir=tmp_path
        )
    assert frozen.read_bytes() == b"invented corrupt snapshot"


@pytest.mark.parametrize("change", ["sql", "access", "mode", "allow"])
def test_snapshot_identity_changes_miss_then_reuse_independently(
    connection, tmp_path, change
):
    query = connection.table("types")
    policy = lambda con: "fixed-build"
    ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
    settings = {}
    if change == "sql":
        query = query.select("id")
    elif change == "access":
        connection._handle.info.return_value["arn"] = (
            "arn:aws:sts::111111111111:assumed-role/other-synthetic-reader/test"
        )
    elif change == "mode":
        settings = {"mode": "audit"}
    else:
        settings = {"allow": {"types": ["id"]}}
    with ckdata.options(**settings):
        ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
        assert connection._handle.query.call_count == 2
        ckdata.collect_using_snapshot(query, freshness=policy, dir=tmp_path)
        assert connection._handle.query.call_count == 2
    assert len(list(tmp_path.glob("snapshot-*.parquet"))) == 2


def test_another_person_signed_in_to_the_same_role_reuses_a_frozen_copy(
    connection, query_result, tmp_path
):
    query = connection.table("types")
    original = ckdata.collect_using_snapshot(query, freshness="never", dir=tmp_path)
    connection._handle.info.return_value["arn"] = (
        "arn:aws:sts::111111111111:assumed-role/synthetic-reader/another-person"
    )
    query_result["reader"] = original.slice(0, 1)
    reused = ckdata.collect_using_snapshot(query, freshness="never", dir=tmp_path)
    assert reused.equals(original, check_metadata=True)
    connection._handle.query.assert_called_once()


def test_other_ibis_backends_require_explicit_source_context(tmp_path):
    backend = ibis.duckdb.connect(":memory:")
    try:
        query = backend.sql("SELECT 1 AS id", schema={"id": "int32"})
        with pytest.raises(ValueError):
            ckdata.collect_using_snapshot(query, freshness="never", dir=tmp_path)
        assert not list(tmp_path.iterdir())
        source = {"database": "invented", "principal": "invented-reader"}
        for _ in range(2):
            assert ckdata.collect_using_snapshot(
                query, freshness="never", dir=tmp_path, source=source
            ).to_pylist() == [{"id": 1}]
        assert len(list(tmp_path.glob("frozen-*.parquet"))) == 1
    finally:
        backend.disconnect()


def test_parallel_frozen_writers_return_the_first_complete_publication(tmp_path):
    path = tmp_path / "frozen.parquet"
    barrier = Barrier(2)

    def publish(value):
        barrier.wait()
        return _snapshot._write_snapshot(
            pa.table({"id": [value]}), path, "invented", True, 1, None
        )

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(publish, [1, 2]))
    winner = pq.ParquetFile(path).read().column("id").to_pylist()
    assert winner in ([1], [2])
    assert all(result.column("id").to_pylist() == winner for result in results)
    assert not list(tmp_path.glob(".ckdata-*"))
    _snapshot._write_snapshot(pa.table({"id": [3]}), path, "invented", False, 2, None)
    assert pq.ParquetFile(path).read().column("id").to_pylist() == [3]


def test_no_freshness_fetches_each_time_saves_nothing_and_warns_once(
    connection, tmp_path
):
    query = connection.table("types")
    folder = tmp_path / "unused"
    with pytest.warns(ckdata.SnapshotWarning):
        first = ckdata.collect_using_snapshot(query, dir=folder)
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        second = ckdata.collect_using_snapshot(query, dir=folder)
    assert first.equals(second)
    assert connection._handle.query.call_count == 2
    assert not folder.exists()


def test_always_fetches_each_time_and_saves_nothing_without_a_warning(
    connection, tmp_path
):
    query = connection.table("types")
    folder = tmp_path / "unused"
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        ckdata.collect_using_snapshot(query, freshness="always", dir=folder)
        ckdata.collect_using_snapshot(query, freshness="always", dir=folder)
    assert connection._handle.query.call_count == 2
    assert not folder.exists()


@pytest.mark.parametrize("level", ["table", "connection", "option"])
def test_never_freezes_from_any_level_of_the_freshness_precedence(
    connection, tmp_path, level
):
    query = connection.table("types", freshness="never" if level == "table" else None)
    if level == "connection":
        connection.freshness = "never"
    settings = {"freshness": "never"} if level == "option" else {}
    with ckdata.options(**settings):
        first = ckdata.collect_using_snapshot(query, name="baseline", dir=tmp_path)
        assert ckdata.collect_using_snapshot(
            query, name="baseline", dir=tmp_path
        ).equals(first)
    connection._handle.query.assert_called_once()
    assert len(list(tmp_path.glob("frozen-baseline-*.parquet"))) == 1


def test_a_new_frozen_copy_always_reports_its_path_and_reuse_stays_quiet(
    connection, tmp_path, capsys
):
    query = connection.table("types")
    with ckdata.options(verbose=False):
        ckdata.collect_using_snapshot(query, freshness="never", dir=tmp_path)
        created = capsys.readouterr().err
        ckdata.collect_using_snapshot(query, freshness="never", dir=tmp_path)
        reused = capsys.readouterr().err
    assert str(next(tmp_path.glob("frozen-*.parquet"))) in created
    assert reused == ""


def test_reuse_is_reported_only_when_verbose(connection, tmp_path, capsys):
    query = connection.table("types")
    ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    assert capsys.readouterr().err == ""
    with ckdata.options(verbose=True):
        ckdata.collect_using_snapshot(query, freshness=DAILY, dir=tmp_path)
    assert str(next(tmp_path.glob("snapshot-*.parquet"))) in capsys.readouterr().err


def test_the_default_folder_ckdata_creates_is_excluded_from_git(
    connection, tmp_path, monkeypatch
):
    monkeypatch.chdir(tmp_path)
    ckdata.collect_using_snapshot(connection.table("types"), freshness="never")
    assert (tmp_path / "ckdata-snapshots" / ".gitignore").read_text() == "*\n"


def test_ckdata_ignores_only_a_default_folder_it_created(
    connection, tmp_path, monkeypatch
):
    monkeypatch.chdir(tmp_path)
    query = connection.table("types")
    existing = tmp_path / "ckdata-snapshots"
    existing.mkdir()
    (existing / "kept.txt").write_text("invented")
    chosen = tmp_path / "chosen"
    ckdata.collect_using_snapshot(query, freshness="never")
    ckdata.collect_using_snapshot(query, freshness="never", dir=chosen)
    with ckdata.options(snapshot_dir=tmp_path / "configured"):
        ckdata.collect_using_snapshot(query, freshness="never")
    for folder in (existing, chosen, tmp_path / "configured"):
        assert len(list(folder.glob("frozen-*.parquet"))) == 1
        assert not (folder / ".gitignore").exists()


def test_one_configured_folder_holds_both_kinds_until_it_is_cleared(
    connection, tmp_path, monkeypatch
):
    monkeypatch.chdir(tmp_path)
    query = connection.table("types")
    ckdata.configure(snapshot_dir=tmp_path / "previous")
    ckdata.collect_using_snapshot(query, freshness=DAILY)
    ckdata.collect_using_snapshot(query, freshness="never")
    assert len(list((tmp_path / "previous").glob("*.parquet"))) == 2
    ckdata.configure(snapshot_dir=None)
    ckdata.collect_using_snapshot(query, freshness="never", name="baseline")
    assert len(list((tmp_path / "previous").glob("*.parquet"))) == 2
    default = tmp_path / "ckdata-snapshots"
    assert len(list(default.glob("frozen-baseline-*.parquet"))) == 1


def test_snapshots_turned_off_fail_before_any_query_or_folder(
    connection, tmp_path, monkeypatch
):
    query = connection.table("types")
    folder = tmp_path / "unused"
    with (
        ckdata.options(snapshots=False),
        pytest.raises(ckdata.SnapshotsOffError),
    ):
        ckdata.collect_using_snapshot(query, freshness="never", dir=folder)
    monkeypatch.setenv("CKDATA_SNAPSHOTS", "false")
    with pytest.raises(ckdata.SnapshotsOffError):
        ckdata.collect_using_snapshot(query, dir=folder)
    assert not connection._handle.query.called
    assert not folder.exists()
    with ckdata.options(snapshots=True):
        ckdata.collect_using_snapshot(query, freshness="never", dir=folder)
    assert len(list(folder.glob("frozen-*.parquet"))) == 1


def test_an_unrecognised_snapshots_flag_fails_rather_than_guessing(
    connection, tmp_path, monkeypatch
):
    monkeypatch.setenv("CKDATA_SNAPSHOTS", "off")
    with pytest.raises(ValueError):
        ckdata.collect_using_snapshot(
            connection.table("types"), freshness="never", dir=tmp_path
        )
    assert not connection._handle.query.called


@read_only_folders
def test_a_read_only_folder_fails_before_the_query_runs(connection, read_only):
    folder = read_only()
    query = connection.table("types")
    with pytest.raises(PermissionError) as failure:
        ckdata.collect_using_snapshot(query, freshness=DAILY, dir=folder)
    assert str(folder) in str(failure.value)
    with pytest.raises(PermissionError) as failure:
        ckdata.collect_using_snapshot(
            query, freshness="never", dir=folder / "missing" / "nested"
        )
    assert str(folder) in str(failure.value)
    assert str(folder / "missing") not in str(failure.value)
    assert not (folder / "missing").exists()
    assert not connection._handle.query.called


def test_a_snapshot_folder_that_is_a_file_or_under_one_fails_before_the_query(
    connection, tmp_path
):
    file = tmp_path / "file"
    file.write_text("invented")
    query = connection.table("types")
    for folder in (file, file / "snapshots"):
        with pytest.raises(PermissionError):
            ckdata.collect_using_snapshot(query, freshness=DAILY, dir=folder)
    with pytest.raises(ValueError):
        ckdata.collect_using_snapshot(query, freshness=DAILY, dir="")
    assert file.read_text() == "invented"
    assert not connection._handle.query.called


@read_only_folders
def test_a_fresh_snapshot_in_a_read_only_folder_is_still_returned(
    connection, tmp_path, read_only
):
    query = connection.table("types")
    folder = tmp_path / "read-only"
    first = ckdata.collect_using_snapshot(query, freshness=DAILY, dir=folder)
    frozen = ckdata.collect_using_snapshot(query, freshness="never", dir=folder)
    read_only()
    assert ckdata.collect_using_snapshot(query, freshness=DAILY, dir=folder).equals(
        first
    )
    assert ckdata.collect_using_snapshot(query, freshness="never", dir=folder).equals(
        frozen
    )
    assert connection._handle.query.call_count == 2
    with pytest.raises(PermissionError):
        ckdata.collect_using_snapshot(query, freshness=DAILY, refresh=True, dir=folder)
    assert connection._handle.query.call_count == 2


@pytest.mark.parametrize(
    "kwargs",
    [
        {"freshness": "never", "name": "../escape"},
        {"freshness": "never", "name": 0},
        {"freshness": "never", "refresh": True},
        {"freshness": "always", "name": "baseline"},
        {"freshness": DAILY, "name": "baseline"},
        {"name": "baseline"},
        {"freshness": "sometimes"},
        {"refresh": 1},
    ],
)
def test_invalid_snapshot_arguments_fail_before_query(connection, tmp_path, kwargs):
    with pytest.raises((ValueError, TypeError)):
        ckdata.collect_using_snapshot(connection.table("types"), dir=tmp_path, **kwargs)
    assert not connection._handle.query.called
    assert not list(tmp_path.iterdir())
