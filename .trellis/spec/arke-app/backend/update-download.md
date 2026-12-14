# Update Downloads: Official Mirror, Route, GitHub

> Where `update.rs` gets a release asset, and what makes a download installable. Read with
> [Capability Packs](./capability-packs.md) for the R2 distribution it mirrors.

## Source order

`update::download_to` tries, in order:

1. **The official mirror** (`update_mirror.rs`): the same asset on the project's Cloudflare R2,
   `build_info::RELEASES_MIRROR` (`https://xarke.180402.xyz/releases/v<version>/<asset>`). An
   empty constant (dev builds, `cargo build`) means no mirror.
2. **The user's download route** (`update_route.rs`) in front of the GitHub URL, or GitHub
   directly when no route is set.
3. **GitHub directly**, when the route request fails or hands out a file that doesn't verify.

A mirror that fails, returns a wrong size, is slower than 32 KB/s after 15 s, or serves bytes
whose `.minisig`/`.sha256` don't check out is dropped and the `.part` is deleted before GitHub
starts: an error page served as 200 may already have written bytes, and resuming GitHub from them
would splice two files. A caller stop (`progress` returns `false`) ends the download; it never
falls back.

## Trust

Nothing from either source is installed without:

- Arke's minisign update key over the bytes, the asset name and the version (`update_sig.rs`);
- the release's `.sha256` when GitHub publishes one (the mirror must carry the same file).

The mirror is a dumb store with no credentials. It never bypasses the signature; a wrong object
only costs a GitHub fallback.

## Publishing

- `cargo xtask build` sets `ARKE_RELEASES_MIRROR` (default above; the env var overrides) for the
  exe build. `cargo build` leaves it empty.
- `cargo xtask publish` uploads to GitHub and signs `dist/<asset>.minisig`.
- `cargo xtask mirror <version>` then uploads the exe/installer with `.sha256` and `.minisig`
  under `releases/v<version>/` using the local `cf` CLI (`--dry-run` prints the commands). It
  takes the files from `dist/` after a local publish; with `--from-github` it downloads the signed
  assets from the published release first (checking each exe against its `.sha256`), which is the
  path after the release workflow signs and publishes. Its HEAD requests and downloads retry three
  times, 700 ms apart: GitHub's asset host dropped TLS handshakes about once in eight tries where
  this was measured, and one release has two dozen URLs. Until it runs, clients see 404 on the
  mirror and fall back to GitHub.

## Resume

Downloads go to `%LOCALAPPDATA%\Xarke\updates\<asset>.part` with `Range` resume. The mirror and
GitHub serve identical bytes, so a mirror attempt resumes whatever `.part` holds; when the mirror
fails, its `.part` is deleted so GitHub never appends to bytes from another response. The final
file is renamed only after the signature and hash pass.

## Logging

`update <version>: downloaded from the mirror` and `mirror unusable (<reason>), using GitHub` at
`info`; signature mismatch at `warn` with the asset name. No user-facing text is added: the
existing download progress and error states cover both sources.

## Tests

- `update_mirror::tests`: URL construction (trailing slash, no `.sha256`), slow threshold and its
  15 s warm-up.
- `update::tests::picks_the_mirror_urls_for_the_chosen_asset`: the mirror follows the chosen
  asset, and an empty base keeps the release on GitHub only.
- `xtask::tests::mirror_takes_only_the_versions_update_assets`: version boundaries
  (`0.43.4` vs `0.43.40`), both brand prefixes, `.sha256`/`.minisig`, never `.md` or other versions.
