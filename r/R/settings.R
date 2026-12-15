#' Connection settings
#'
#' Connection arguments take precedence over configuration. `ckdata.workgroup`
#' and `ckdata.schema` options take precedence over their environment settings.
#' The environment names are `CKDATA_PROFILE`, `CKDATA_REGION`,
#' `CKDATA_WORKGROUP`, `CKDATA_SCHEMA`, `CKDATA_ROLE_ARN` and
#' `CKDATA_OUTPUT_LOCATION`.
#'
#' Empty and absent variables both count as unset on every platform. To bypass
#' an inherited optional setting, pass an explicit NULL connection argument.
#' Reading a setting never changes the process's AWS environment.
#'
#' The retired ckdata-r package read `CK_DATALAKE_INTERNAL_PROFILE`,
#' `CK_DATALAKE_REGION`, `CK_DATALAKE_WORKGROUP`, `CK_DATALAKE_SCHEMA`,
#' `CK_DATALAKE_ROLE_ARN` and `CK_DATALAKE_S3_STAGING_DIR`. ckdata does not.
#' One of those set without its current name is an error naming the rename,
#' so a connection never starts on half of an old configuration.
#'
#' Both managed helpers and explicit DBI connections use this configuration.
#' Explicit NULL for `profile`, `region`, `role_arn` or `output_location` bypasses
#' that setting. Without package-specific profile or region settings, the normal
#' AWS SDK chain applies, including `AWS_PROFILE`, `AWS_REGION`, shared profiles
#' and workload credentials. No account, role, region or workgroup is built in.
#' The schema defaults to `"default"`; configure it explicitly for CourseKata.
#'
#' The workgroup supplies the result location and encryption settings by default.
#' `CKDATA_OUTPUT_LOCATION` can supply or override the S3 prefix when the workgroup
#' permits client settings. Enforced workgroup settings always take precedence.
#'
#' A named `profile` argument selects that profile's authentication provider,
#' ignoring SSO environment settings and unrelated ambient access keys. Without
#' an explicit profile, `CKDATA_PROFILE` selects a profile
#' unless direct SSO settings take precedence. Without ckdata authentication
#' settings, the standard AWS credential chain applies, including `AWS_PROFILE`.
#'
#' Direct SSO uses `sso_start_url`, `sso_region`, `sso_account_id` and
#' `sso_role_name`, or the corresponding `CKDATA_SSO_*` environment variables.
#' Individual arguments override their environment settings. Missing fields can
#' come from one selected plain SSO profile; role chains are never inherited by
#' direct SSO. Individual SSO overrides of an explicitly selected chained profile
#' are rejected. `CKDATA_SSO_SESSION` optionally names a shared login session;
#' `CKDATA_SSO_REGISTRATION_SCOPES` defaults to `sso:account:access`.
#'
#' `CKDATA_ROLE_ARN` optionally requires an additional role. AWS providers renew
#' temporary credentials while their source permits; there is no fixed connection
#' lifetime. A profile already targeting the exact required role is reused.
#' Other sources must assume it successfully; failure never permits data access
#' with the source identity. No extra IAM lookup permission is needed.
#'
#' Interactive R connections offer AWS SSO browser sign-in through AWS CLI v2
#' when silent renewal cannot restore the resolved SSO source. A running request
#' stays in its original native job during sign-in; SQL is not resubmitted.
#' Set `login = FALSE` in `DBI::dbConnect()`, `options(ckdata.login = FALSE)` or
#' `CKDATA_LOGIN=false` to fail instead. The argument overrides the option, and
#' the option overrides the variable; otherwise the default is
#' [rlang::is_interactive()]. Scripts and jobs default to fail-fast. This controls
#' ckdata's login process, not an external profile `credential_process` helper.
#' Each top-level connection, query or fetch permits one browser login and one
#' credential retry. Failed login, cancellation or a failed retry stops the
#' operation. Permission denials never trigger browser login or profile hunting.
#' AWS owns token caching; direct SSO uses a private subprocess-only config file
#' that is removed after the login process exits. The R process's AWS environment
#' and the user's AWS configuration are not modified.
#'
#' Snapshot freshness and the snapshot folder change which data a script
#' reads, so no environment variable sets them: see [ckdata_options].
#' `CKDATA_SNAPSHOTS=false` turns [collect_using_snapshot()] off for an
#' environment where a snapshot could not be kept.
#' @name ckdata_settings
NULL

# Blank and absent settings use the same fallback.
config_env <- function(name) {
  value <- Sys.getenv(name, unset = "")
  if (nzchar(value)) {
    return(value)
  }
  retired <- c(
    CKDATA_PROFILE = "CK_DATALAKE_INTERNAL_PROFILE",
    CKDATA_REGION = "CK_DATALAKE_REGION",
    CKDATA_WORKGROUP = "CK_DATALAKE_WORKGROUP",
    CKDATA_SCHEMA = "CK_DATALAKE_SCHEMA",
    CKDATA_ROLE_ARN = "CK_DATALAKE_ROLE_ARN",
    CKDATA_OUTPUT_LOCATION = "CK_DATALAKE_S3_STAGING_DIR"
  )
  old <- unname(retired[name])
  if (!is.na(old) && nzchar(Sys.getenv(old, unset = ""))) {
    rlang::abort(
      paste0("ckdata: `", old, "` was renamed `", name, "`"),
      class = "ckdata_renamed_setting"
    )
  }
  NULL
}

config_flag <- function(name) {
  value <- config_env(name)
  if (rlang::is_null(value)) {
    return(NULL)
  }
  if (!value %in% c("true", "false")) {
    rlang::abort(paste0("ckdata: `", name, "` must be true or false"))
  }
  value == "true"
}
