# Note: Any variables prefixed with `.` are used for text
# replacement in the Makevars.in and Makevars.win.in

# Cargo enforces the rust-version declared in the Rust manifests.

# Keep the standard library's notices from the compiler that builds this package.
rustc <- Sys.getenv("RUSTC", unset = "rustc")
sysroot <- system2(rustc, c("--print", "sysroot"), stdout = TRUE)
if (length(sysroot) != 1L || !is.null(attr(sysroot, "status"))) {
  stop("Could not locate the build compiler's Rust notices.", call. = FALSE)
}
rust_docs <- file.path(sysroot, "share", "doc", "rust")
rust_notices <- file.path("inst", "licenses", "rust")
if (dir.exists(rust_notices) && unlink(rust_notices, recursive = TRUE) != 0L) {
  stop("Could not refresh the generated Rust notices.", call. = FALSE)
}
dir.create(rust_notices, recursive = TRUE, showWarnings = FALSE)
copied <- file.copy(
  file.path(rust_docs, c("COPYRIGHT-library.html", "licenses")),
  rust_notices,
  recursive = TRUE,
  overwrite = TRUE
)
if (!all(copied)) {
  stop(
    "Rust standard-library notices are missing from the selected toolchain.",
    call. = FALSE
  )
}
rust_info <- system2(rustc, "-vV", stdout = TRUE)
writeLines(rust_info, file.path(rust_notices, "rustc.txt"))

# check DEBUG and NOT_CRAN environment variables
env_debug <- Sys.getenv("DEBUG")
env_not_cran <- Sys.getenv("NOT_CRAN")

# check if the vendored zip file exists
vendor_exists <- file.exists("src/rust/vendor.tar.xz")

is_not_cran <- env_not_cran != ""
is_debug <- env_debug != ""

if (is_debug) {
  # if we have DEBUG then we set not cran to true
  # CRAN is always release build
  is_not_cran <- TRUE
  message("Creating DEBUG build.")
}

if (!is_not_cran) {
  message("Building for CRAN.")
}

# we set cran flags only if NOT_CRAN is empty and if
# the vendored crates are present.
.cran_flags <- ifelse(
  !is_not_cran && vendor_exists,
  "-j 2 --offline",
  ""
)

# when DEBUG env var is present we use `--debug` build
.profile <- ifelse(is_debug, "", "--release")
# An explicit Cargo target directory belongs to the caller, outside the package's cleanup.
.clean_targets <- ifelse(
  is_debug || nzchar(Sys.getenv("CARGO_TARGET_DIR")),
  "",
  '"$(TARGET_DIR)"'
)

# We specify this target when building for webR
webr_target <- "wasm32-unknown-emscripten"

# here we check if the platform we are building for is webr
is_wasm <- identical(R.version$platform, webr_target)

# print to terminal to inform we are building for webr
if (is_wasm) {
  message("Building for WebR")
}

# we check if we are making a debug build or not
# if so, the LIBDIR environment variable becomes:
# LIBDIR = $(TARGET_DIR)/{wasm32-unknown-emscripten}/debug
# this will be used to fill out the LIBDIR env var for Makevars.in
target_libpath <- if (is_wasm) "wasm32-unknown-emscripten" else NULL
cfg <- if (is_debug) "debug" else "release"

# used to replace @LIBDIR@
.libdir <- paste(c(target_libpath, cfg), collapse = "/")

# use this to replace @TARGET@
# we specify the target _only_ on webR
# there may be use cases later where this can be adapted or expanded
.target <- ifelse(is_wasm, paste0("--target=", webr_target), "")

# add panic exports only for WASM builds
.panic_exports <- ifelse(
  is_wasm,
  "CARGO_PROFILE_DEV_PANIC=\"abort\" CARGO_PROFILE_RELEASE_PANIC=\"abort\" ",
  ""
)

# On macOS, build every object for the oldest macOS this R supports, unless the builder chose a
# target (R-universe does). Otherwise rustc, the C compiler and the linker each pick their own,
# and the linker's warnings about newer objects fail R CMD check.
.macos_target <- ""
if (
  Sys.info()[["sysname"]] == "Darwin" &&
    !nzchar(Sys.getenv("MACOSX_DEPLOYMENT_TARGET"))
) {
  load_commands <- tryCatch(
    system2(
      "otool",
      c("-l", shQuote(file.path(R.home("lib"), "libR.dylib"))),
      stdout = TRUE,
      stderr = FALSE
    ),
    error = function(e) character()
  )
  minos <- grep("^[[:space:]]*minos[[:space:]]", load_commands, value = TRUE)
  if (length(minos) > 0) {
    .macos_target <- paste(
      "export MACOSX_DEPLOYMENT_TARGET =",
      sub("^[[:space:]]*minos[[:space:]]+", "", minos[1])
    )
    message(
      "Targeting macOS ",
      sub("^export MACOSX_DEPLOYMENT_TARGET = ", "", .macos_target),
      ", R's own minimum."
    )
  }
}

windows_linker <- function() {
  r <- file.path(R.home("bin"), "R.exe")
  config <- function(name) {
    value <- system2(r, c("CMD", "config", name), stdout = TRUE)
    if (!is.null(attr(value, "status"))) {
      stop("R could not report ", name, ".", call. = FALSE)
    }
    paste(value, collapse = " ")
  }
  settings <- c("SHLIB_LD", "SHLIB_LDFLAGS", "LDFLAGS")
  driver <- vapply(settings, config, character(1))
  command <- paste(c(driver, "-Wl,--version"), collapse = " ")
  output <- system(command, intern = TRUE)
  if (!length(output) || !is.null(attr(output, "status"))) {
    stop("Could not identify the linker for ckdata.dll.", call. = FALSE)
  }
  output
}

# Older GNU linkers corrupt native thread-local storage in Windows Rust DLLs.
windows_link_flags <- function(rust_info, sysroot) {
  release <- grep("^release: ", rust_info, value = TRUE)
  rust_version <- sub("^release: ([0-9.]+).*", "\\1", release)
  if (numeric_version(rust_version) < "1.101") {
    return("")
  }

  ld <- grep("^GNU ld ", windows_linker(), value = TRUE)
  if (!length(ld)) {
    return("")
  }
  ld_version <- regmatches(ld, regexpr("[0-9]+[.][0-9.]+", ld))
  if (numeric_version(ld_version) >= "2.44") {
    return("")
  }

  host <- sub("^host: ", "", grep("^host: ", rust_info, value = TRUE))
  lld_dir <- file.path(sysroot, "lib", "rustlib", host, "bin", "gcc-ld")
  lld_dir <- chartr("\\", "/", lld_dir)
  if (!file.exists(file.path(lld_dir, "ld.lld.exe"))) {
    stop(
      "Linking ckdata.dll with Rust ",
      rust_version,
      " requires GNU ld 2.44 or newer or Rust's bundled LLD. ",
      "Found GNU ld ",
      ld_version,
      " and no ld.lld.exe in ",
      lld_dir,
      ".",
      call. = FALSE
    )
  }
  message("Using Rust's LLD for ckdata.dll with GNU ld ", ld_version, ".")
  sprintf('-fuse-ld=lld "-B%s"', lld_dir)
}

is_windows <- .Platform[["OS.type"]] == "windows"
.link_flags <- ""
if (is_windows && R.version$arch == "x86_64") {
  .link_flags <- windows_link_flags(rust_info, sysroot)
}

# if windows we replace in the Makevars.win.in
mv_fp <- ifelse(
  is_windows,
  "src/Makevars.win.in",
  "src/Makevars.in"
)

# set the output file
mv_ofp <- ifelse(
  is_windows,
  "src/Makevars.win",
  "src/Makevars"
)

# delete the existing Makevars{.win/.wasm}
if (file.exists(mv_ofp)) {
  message("Cleaning previous `", mv_ofp, "`.")
  invisible(file.remove(mv_ofp))
}

# read as a single string
mv_txt <- readLines(mv_fp)

# replace placeholder values
new_txt <- gsub("@CRAN_FLAGS@", .cran_flags, mv_txt) |>
  gsub("@PROFILE@", .profile, x = _) |>
  gsub("@CLEAN_TARGET@", .clean_targets, x = _) |>
  gsub("@LIBDIR@", .libdir, x = _) |>
  gsub("@TARGET@", .target, x = _) |>
  gsub("@LINK_FLAGS@", .link_flags, x = _, fixed = TRUE) |>
  gsub("@PANIC_EXPORTS@", .panic_exports, x = _) |>
  gsub("@MACOS_TARGET@", .macos_target, x = _)

message("Writing `", mv_ofp, "`.")
con <- file(mv_ofp, open = "wb")
writeLines(new_txt, con, sep = "\n")
close(con)

message("`tools/config.R` has finished.")
