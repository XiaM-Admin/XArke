# Rename verification

Date: 2026-12-12, updated 2026-12-13

## Nightly build

`cargo xtask build nightly --arch x64 --legacy-assets` (Inno Setup not installed, so no
installer was produced):

- `dist/xarke-0.42.0-nightly.20261212.exe`: 60,152,320 B (57.4 MiB), SHA-256
  `fecef12e24f9c74a2714c70f6f07d56b310d68314eaa6913b689c9b1de77cae6`
- `dist/arke-0.42.0-nightly.20261212.exe`: same bytes and SHA-256; its `.sha256` names the alias
- Version resource: ProductName `Xarke`, FileDescription `Xarke`, InternalName `xarke`,
  OriginalFilename `xarke.exe`, FileVersion `0.42.0-nightly.20261212`
- Capability packs staged under `dist/packs` (5 files, 42,656,827 B):
  `catalog-x64.json`, VLC `3.0.24/x64/payload.zip`, PDFium `160.0.8193.0/x64/payload.zip`
  and both `.sha256` sidecars

## Stable build

Inno Setup 6.7.4 was installed at `%LOCALAPPDATA%\InnoSetup-6.7.4\ISCC.exe`, and
`cargo xtask build stable --arch x64 --legacy-assets` produced:

- `dist/xarke-0.42.0.exe`: 60,155,904 B (57.4 MiB), SHA-256
  `1006f230809c644a08e80c48422434d0f1252d38327ad40498ece3f4aa4d446a`
- `dist/xarke-0.42.0-setup.exe`: 16,512,365 B (15.7 MiB), SHA-256
  `22a1274594e2f0dd12c9f7d8e8188719c39b87ea53edd5abd49d85b171f8c432`
- `dist/arke-0.42.0.exe` and `dist/arke-0.42.0-setup.exe`: same bytes, each with its own
  `.sha256` sidecar
- Version resources: exe ProductName/FileDescription `Xarke`; setup ProductName `Xarke`,
  FileDescription `Xarke setup`, CompanyName `Xarke contributors`
- The setup compresses to 15.7 MiB while the 0.41 setup was about 56.2 MiB; the 42.7 MB of
  capability packs are no longer embedded.

The release version bump left `Cargo.lock` at 0.41.0; `cargo check --locked` exposed it.
`fdff870` refreshes the lockfile and `v0.42.0` points at that commit.

## Tests

- `cargo test -p arke-app --bin arke -- update:: tests::quiet_update:: paths:: bench_index::
  uninstall::tests:: win::tests::arke_temp_copies_are_not_recorded_as_recent --test-threads=1`:
  **56 passed, 0 failed, 2 ignored**
- Window-title groups: `window_title` 2 passed, `tests::place_names` 18 passed,
  `tests::computer_search` 10 passed
- `cargo test -p xtask`: **27 passed, 0 failed**
- `cargo check --workspace`: passed
- `cargo fmt --all -- --check`: passed
- `cargo xtask i18n status`: app.yml 1661 keys in each of 7 locales; core.yml 109; remote.yml 20

Full serial suite: **2044 passed, 13 failed, 48 ignored** in 511 s. The 13 are environment/shared-state
failures unrelated to the rename: Windows collation order (`chinese_file_names_sort_without_panic`),
process-wide cold-start state (three tests), a font/layout measurement, tests that require a DLL not
already loaded in the process (cloud/restart-manager/network), and Recycle Bin permission failures in
this sandbox. Each passes alone where the test itself says to run it alone; the rename groups pass
both alone and together.

## Not verified here

- A first-run GUI check of the data migration (the unit tests cover whole-folder move, existing
  destination, and log rename).
- ARM64 packaging on this machine. The cross-build fails because the installed Visual Studio
  lacks the ARM64 `cl.exe`/`link.exe`; CI's windows-latest image has them.
- GitHub Actions did not start a run for either tag push, so the published release page has no
  binary assets. The local `dist` files above are the verified artifacts.
