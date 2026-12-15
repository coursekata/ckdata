"""Exercise file-checking glue with synthetic repositories and native checkers."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/repo-files.py"


@pytest.fixture
def repository(tmp_path, monkeypatch):
    # Hooks inherit the caller's repository locators. Clear Git's own list so
    # fixture commands cannot add files to the caller's real index.
    variables = subprocess.check_output(
        ["git", "rev-parse", "--local-env-vars"], text=True
    ).splitlines()
    for variable in variables:
        monkeypatch.delenv(variable, raising=False)
    subprocess.run(["git", "init", "-q", str(tmp_path)], check=True)
    git_dir = subprocess.check_output(
        ["git", "rev-parse", "--absolute-git-dir"], cwd=tmp_path, text=True
    )
    assert Path(git_dir.strip()).resolve() == (tmp_path / ".git").resolve()
    return tmp_path


def invoke(directory, *arguments, env=None):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *arguments],
        cwd=directory,
        env={**os.environ, **(env or {})},
        capture_output=True,
        text=True,
        check=False,
    )


def test_style_check_reports_native_formatter_changes_without_editing_source(tmp_path):
    source = tmp_path / "example.py"
    source.write_bytes(b"answer = 42  \n\n")
    result = invoke(tmp_path, "style", "example.py")
    assert result.returncode == 1, result.stderr
    assert source.read_bytes() == b"answer = 42  \n\n"
    result = invoke(tmp_path, "style", "--fix", "example.py")
    assert result.returncode == 0, result.stderr
    assert source.read_bytes() == b"answer = 42\n"
    assert invoke(tmp_path, "style", "example.py").returncode == 0


def test_style_preserves_generated_notices_and_linked_files(tmp_path):
    work = tmp_path / "work"
    outside = tmp_path / "outside"
    outside.mkdir()
    external = outside / "external.txt"
    external.write_bytes(b"preserve this  \n\n")
    notices = ("python/THIRD_PARTY_LICENSES.txt", "NOTICE")
    for path in notices:
        target = work / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"preserve this  \n\n")
    (work / "linked.txt").symlink_to(external)
    (work / "linked-directory").symlink_to(outside, target_is_directory=True)
    result = invoke(
        work,
        "style",
        "--fix",
        *notices,
        "linked.txt",
        "linked-directory/external.txt",
    )
    assert result.returncode == 0, result.stderr
    assert external.read_bytes() == b"preserve this  \n\n"
    for path in notices:
        assert (work / path).read_bytes() == b"preserve this  \n\n"


def test_file_selection_prunes_private_directories_and_generated_r_bindings(repository):
    # These are entirely synthetic fixtures, containing no author-owned material.
    for path in ("r/R/example.R", "r/R/extendr-wrappers.R", "synthetic-saga/hidden.R"):
        target = repository / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text("answer <- 42\n")
    result = invoke(repository, "r-files")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == ["r/R/example.R"]


def test_secret_scan_uses_staged_blobs_without_touching_unstaged_edits(repository):
    source = repository / "example.py"
    source.write_text("staged content\n")
    subprocess.run(["git", "add", "example.py"], cwd=repository, check=True)
    source.write_text("unstaged content\n")
    commands = repository / "bin"
    commands.mkdir()
    scanner = commands / "gitleaks"
    scanner.write_text(
        f"#!{sys.executable}\n"
        "import pathlib, sys\n"
        "assert sys.argv[1:-1] == ['dir', '--no-banner', '--redact']\n"
        "assert (pathlib.Path(sys.argv[-1]) / 'example.py').read_text() == 'staged content\\n'\n"
        "raise SystemExit(7)\n"
    )
    scanner.chmod(0o700)
    result = invoke(
        repository,
        "secrets",
        env={"PATH": str(commands) + os.pathsep + os.environ["PATH"]},
    )
    assert result.returncode == 7, result.stdout + result.stderr
    assert source.read_text() == "unstaged content\n"
