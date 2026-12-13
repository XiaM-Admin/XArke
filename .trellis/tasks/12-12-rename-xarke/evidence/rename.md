# Rename verification

Date: 2026-12-12

## Build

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

- Inno Setup is not installed on this machine, so `xarke-*-setup.exe` could not be compiled.
- A first-run GUI check of the data migration (the unit tests cover whole-folder move, existing
  destination, and log rename).
- ARM64 build/publish (no ARM64 toolchain used for this local build).
