"""Python conditions; native errors retain query and cancellation details."""

from ._native import Error as CkDataError


class SignInError(CkDataError):
    """The requested AWS SSO browser sign-in could not complete."""


class ColumnWarning(UserWarning):
    """A query uses a deprecated or unstable source column."""


class ColumnPolicyError(ValueError):
    """Publish mode would leave a query with no output columns."""


class SnapshotWarning(UserWarning):
    """A snapshot could not be read or written."""


class StaleSnapshotWarning(SnapshotWarning):
    """A refresh failed and an available stale snapshot was returned."""


class SnapshotError(ValueError):
    """An existing snapshot is unreadable and has been preserved."""


class SnapshotsOffError(RuntimeError):
    """This environment has turned collect_using_snapshot() off."""
