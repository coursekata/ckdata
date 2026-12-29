# Dependency maintenance

The repository owner listed in [CODEOWNERS](CODEOWNERS) reviews dependency findings. Review the complete inventory on dependency pull requests, before a release, and during monthly lock maintenance. Recheck the deferred items below whenever a parent package releases, an advisory changes, or the affected feature becomes reachable from untrusted input.

The shared quality workflow gates fixed HIGH/CRITICAL findings. The repository inventory retains UNKNOWN, LOW and MEDIUM findings, unfixed advisories, and development dependencies. OSV also reports Rust maintenance advisories that Trivy's vulnerability database may omit. No severity or fix filter belongs in the inventory. A clean Trivy result alone is insufficient to close a maintenance finding.

CI uses OSV-Scanner directly on both Cargo locks and `uv.lock`.
Native JSON reports retain all packages, all vulnerabilities
and Rust maintenance advisories. No generated
requirements file or custom registry API client is used.

To audit the project locks locally with [OSV-Scanner](https://google.github.io/osv-scanner/installation/):

```sh
osv-scanner scan source --lockfile Cargo.lock --lockfile r/src/rust/Cargo.lock \
  --lockfile uv.lock --all-packages --all-vulns --format json \
  --output-file /tmp/ckdata-dependency-audit.json
```

OSV's exit status 1 means findings exist; other unsuccessful statuses fail CI.
Reports remain available for review. Trivy scans each real lockfile directly with
`--include-dev-deps`; the inventory includes every severity and unfixed finding,
and a separate invocation gates fixed HIGH/CRITICAL findings. No test constructs
a replacement dependency graph to verify the upstream scanners.

A finding is closed when the dependency no longer resolves to an affected version, with a fresh audit attached. For a finding that cannot yet be fixed, record the exact advisory, package, parent constraint, owner and next review trigger here. Keep it visible in reports. Do not add an ignore rule, widen an upstream dependency constraint, edit a generated hook environment, or use an unreviewed fork to make a report pass. New vulnerability findings need an explicit risk decision by the repository owner; the entries below do not accept other advisories or future versions automatically.

## Current findings requiring follow-up

All entries remain visible in the complete inventory. The repository owner reviews security advisories immediately.

| Finding | Scope and present constraint | Action and review trigger |
|---|---|---|
| [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html), unmaintained | Arrow and PyO3 require `chrono 0.4.45` in the resolved graph. The advisory covers all versions. | Recheck Arrow, PyO3 and their time zone dependencies for replacements at each release. |
| [RUSTSEC-2026-0555](https://rustsec.org/advisories/RUSTSEC-2026-0555.html), unmaintained | Arrow and PyO3 pull in `chrono-tz 0.10.4`. The advisory covers all versions. | Recheck Arrow and PyO3 for a maintained time zone library at each release. |
| [RUSTSEC-2024-0436](https://rustsec.org/advisories/RUSTSEC-2024-0436.html), informational/unmaintained | `paste 1.0.15`, required by the current `extendr-api 0.9.0`. No patched paste release. This advisory reports maintenance status and assigns no disclosed vulnerability or CVSS score. | Monitor extendr for a release that removes/replaces paste. Reevaluate the R binding dependency if a security advisory appears, the replacement is released, or maintenance stops blocking an upgrade. Review monthly; do not fork extendr solely to silence this informational finding. |

## Updating locks and independent environments

Update both Cargo locks in one change and review their dependency differences. The root lock previously lagged `cc 1.11.0`, `crc32fast 1.5.4`, and `ctutils 0.4.8`; the R lock already contained those versions. Targeted commands are:

```sh
for manifest in Cargo.toml r/src/rust/Cargo.toml; do
  cargo update --manifest-path "$manifest" -p cc --precise 1.11.0
  cargo update --manifest-path "$manifest" -p crc32fast --precise 1.5.4
  cargo update --manifest-path "$manifest" -p ctutils --precise 0.4.8
done
```

`generic-array 0.14.9` looks compatible by its own version range, but `crypto-common 0.1.7` requires `generic-array =0.14.7` exactly. A targeted update to 0.14.9 fails in both workspaces. Retain 0.14.7 until a parent release changes that requirement; do not hand-edit either lock. The 1.4.5 line is a separate breaking upgrade.

The shared Python development environment is declared in root `pyproject.toml`
and pinned in `uv.lock`. The default group covers pytest and the repository
tools (Just, Lefthook, Ruff, Air, identify and the upstream file checkers).
`bindings` adds the native build, PyArrow and frame-library tools. The Python
package metadata remains under `python/`. No test has a separate lockfile.
The workspace's `tool.uv.exclude-newer` enforces a seven-day wait during ordinary
updates and lock maintenance. Refresh with:

```sh
uv lock --upgrade
uv run --locked pytest
uv run --locked --group bindings --all-packages pytest python/tests
```

Renovate's PEP621 manager supports the shared uv workspace lock and monthly
lock maintenance. The former custom script-lock updater has been removed;
[Renovate's standard support](https://docs.renovatebot.com/modules/manager/pep621/)
owns Python dependency and lock refreshes. The retired AWS probe's boto3 and
botocore dependencies are no longer part of the development environment.

The dependency inventory covers every public registry version in both Cargo
locks and `uv.lock`, including optional development groups and platform branches.
Scanner coverage is verified; fixed HIGH/CRITICAL findings fail CI. Informational,
low, moderate and unfixed advisories remain visible for owner review.

R package dependencies and isolated Python build-backend resolution are not
represented as locked by `uv.lock`. Retain R `sessionInfo()` and actual package
build/test versions in release evidence. Review CRAN versions for bit64,
nanoarrow, tibble and testthat monthly; Renovate has no native CRAN manager.
`RoxygenNote` records the generator used rather than an install constraint.
Regenerate documentation with roxygen2 8.1.1 when documentation next changes.

## Upgrades constrained by current parents

`aws-config` exposes one private SSO token error through the deprecated
`Error::cause()` method instead of `Error::source()`; see its
[SSO token implementation](https://github.com/awslabs/aws-sdk-rust/blob/main/sdk/aws-config/src/sso/token.rs).
The core follows that legacy link to the cache error's typed I/O source so a
filesystem failure does not trigger browser login. Recheck this compatibility
fallback on AWS SDK updates and remove it when the SDK exposes the modern source
chain. Offline auth tests exercise the actual SDK wrapper with a filesystem fault.

The following parent requirements constrain upgrades. Check the resolved graph with `cargo metadata --locked --format-version 1` in both workspaces when a parent releases. Multiple major versions can coexist when parents require different versions.

| Package | Locked → newer stable | Blocking parent requirement |
|---|---|---|
| `block-buffer` | 0.10.4 → 0.12.1 | `digest 0.10.7: ^0.10` |
| `cpufeatures` | 0.2.17 → 0.3.1 | `sha1 0.10.7: ^0.2` |
| `crypto-common` | 0.1.7 → 0.2.2 | `digest 0.10.7: ^0.1.3` |
| `digest` | 0.10.7 → 0.11.3 | `crc-fast 1.10.0: ^0.10`; `sha1 0.10.7: ^0.10.7` |
| `generic-array` | 0.14.7 → 1.4.5 | `block-buffer 0.10.4: ^0.14`; `crypto-common 0.1.7: =0.14.7` |
| `getrandom` | 0.2.17 → 0.4.3 | `const-random-macro 0.1.16: ^0.2.0`; `ring 0.17.14: ^0.2.10` |
| `getrandom` | 0.3.4 → 0.4.3 | `ahash 0.8.12: ^0.3.1` |
| `lru` | 0.18.5 → 0.19.0 | `aws-sdk-s3 1.166.0: ^0.18.2` |
| `nom` | 7.1.3 → 8.0.0 | `cbor-diag 0.1.12: ^7.1.3` |
| `num-bigint` | 0.4.8 → 0.5.1 | `cbor-diag 0.1.12: ^0.4.3`; `num-rational 0.4.2: ^0.4.0` |
| `phf` | 0.12.1 → 0.14.0 | `chrono-tz 0.10.4: ^0.12` |
| `phf_shared` | 0.12.1 → 0.14.0 | `phf 0.12.1: ^0.12.0` |
| `r-efi` | 5.3.0 → 7.1.0 | `getrandom 0.3.4: ^5.1` |
| `r-efi` | 6.0.0 → 7.1.0 | `getrandom 0.4.3: ^6` |
| `roxmltree` | 0.14.1 → 0.21.2 | `aws-smithy-protocol-test 0.64.0: ^0.14.1` |
| `sha1` | 0.10.7 → 0.11.0 | `aws-config 1.15.0: ^0.10` |
| `spin` | 0.10.1 → 0.12.3 | `crc-fast 1.10.0: ^0.10.0` |
| `syn` | 2.0.119 → 3.0.10 | `aws-smithy-runtime-api-macros 1.2.0: ^2.0.114`; `extendr-macros 0.9.0: ^2.0.109`; `tracing-attributes 0.1.31: ^2.0`; `windows-implement 0.60.2: ^2.0`; `windows-interface 0.59.3: ^2.0`; `zerocopy-derive 0.8.63: ^2.0.46` |
| `wasi` | 0.11.1+wasi-snapshot-preview1 → 0.14.7+wasi-0.2.4 | `getrandom 0.2.17: ^0.11`; `mio 1.2.6: ^0.11.0` |
| `wasip2` | 1.0.4+wasi-0.2.12 → 2.0.1+wasi-0.2.12 | `getrandom 0.3.4: ^1` |
| `windows-core` | 0.62.2 → 0.100.0 | `iana-time-zone 0.1.65: >=0.56, <=0.62` |
| `windows-implement` | 0.60.2 → 0.100.0 | `windows-core 0.62.2: ^0.60.2` |
| `windows-interface` | 0.59.3 → 0.100.0 | `windows-core 0.62.2: ^0.59.3` |
| `windows-link` | 0.2.1 → 0.100.0 | `chrono 0.4.45: ^0.2`; `windows-core 0.62.2: ^0.2.1`; `windows-result 0.4.1: ^0.2.1`; `windows-strings 0.5.1: ^0.2.1`; `windows-sys 0.61.2: ^0.2.1` |
| `windows-result` | 0.4.1 → 0.100.0 | `windows-core 0.62.2: ^0.4.1` |
| `windows-strings` | 0.5.1 → 0.100.0 | `windows-core 0.62.2: ^0.5.1` |
| `windows-sys` | 0.52.0 → 0.61.2 | `ring 0.17.14: ^0.52` |
| `windows-targets` | 0.52.6 → 0.53.5 | `windows-sys 0.52.0: ^0.52.0` |
| `windows_aarch64_gnullvm` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_aarch64_msvc` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_i686_gnu` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_i686_gnullvm` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_i686_msvc` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_x86_64_gnu` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_x86_64_gnullvm` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `windows_x86_64_msvc` | 0.52.6 → 0.53.1 | `windows-targets 0.52.6: ^0.52.6` |
| `wit-bindgen` | 0.57.1 → 0.63.0 | `wasip2 1.0.4+wasi-0.2.12: ^0.57.1` |

Upgrade Arrow and Parquet together within the range supported by `pyo3-arrow`. Check every Arrow component in both locks, including `arrow-cast` and `arrow-ord` in the Python build.

The Windows 0.100.0 family also needs an MSRV decision: `windows-core`, `windows-implement`, `windows-interface`, `windows-result`, and `windows-strings` require Rust 1.95, above the declared 1.94.1 minimum. `windows-link 0.100.0` requires 1.85, but its current parents still request 0.2. A compatible parent release alone does not authorize raising the project minimum. Test the declared minimum and the supported Windows R build before changing it.
