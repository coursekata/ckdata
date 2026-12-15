# ckdata refuses to read past a retired name, and a developer's shell may still export one.
retired <- grep("^CK_DATALAKE_", names(Sys.getenv()), value = TRUE)
if (length(retired) > 0L) {
  withr::local_envvar(
    rlang::set_names(rep(NA_character_, length(retired)), retired),
    .local_envir = testthat::teardown_env()
  )
}
