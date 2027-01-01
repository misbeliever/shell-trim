# Releasing `trm`

## Steps

1. **Check build, tests & README commands**
   ```sh
   make fmt && make lint && make test
   ```
   - Build the release binary and check `./target/release/trm --version` and `--help`.
   - Smoke-test the README's `trm` command examples against that binary; update examples if command syntax or output changed.
   - Run `python3 scripts/render-demo.py target/release/trm` on a Mac with Swift (elsewhere `assets/demo.gif` stays as it is), read `git diff assets` and watch the animation. A changed picture is a changed output: it belongs in `CHANGELOG.md`.
   - Check the release binary size (`du -h target/release/trm`) against the previous release and investigate unexpected growth.
   - Run `python3 scripts/compare-versions.py <previous binary> <new binary>`. It repeats what Claude Code ran on this machine in the last two weeks and lists every line that the new version no longer shows, and every line that it adds to an outline or a `-s` answer. Read them all, and name each intended loss in `CHANGELOG.md`; fix the others before tagging.
   - Run `python3 scripts/benchmark-latency.py <binary>` on the previous release binary and the new one, back to back on the same machine, and explain any rise over about 20% in median, p95 or peak RSS before tagging.
2. **Bump version & changelog**
   - Update `version` in `Cargo.toml` and run `cargo check` so `Cargo.lock` updates.
   - Rename `## Unreleased` in `CHANGELOG.md` to `## vX.Y.Z — Short Title`, and check it with `scripts/release-notes.sh vX.Y.Z`.
3. **Commit, tag & push**
   ```sh
   git add Cargo.toml Cargo.lock CHANGELOG.md assets
   git commit -m "Release vX.Y.Z: <short summary>"
   git tag vX.Y.Z
   git push origin main vX.Y.Z
   ```
   `.github/workflows/release.yml` automatically:
   - stops if the tag is not the version in `Cargo.toml`, or if `CHANGELOG.md` has no section for it,
   - runs `cargo test --locked` on macOS (Apple Silicon) and Linux; nothing is published unless both pass and every build succeeds (the Intel macOS binary is cross-compiled and not run),
   - builds `macos-arm64`, `macos-x86_64`, and `linux-x86_64` tarballs + `.sha256` files,
   - publishes the GitHub Release from the matching `CHANGELOG.md` section, and
   - updates `Formula/trm.rb` in [`misbeliever/homebrew-tap`](https://github.com/misbeliever/homebrew-tap).
   After the workflow completes, verify all three platform tarballs and checksums are attached.

4. *(Optional)* Reinstall locally: `make install`

## Updating actions

Actions in both workflows (`ci.yml` and `release.yml`) are pinned to full commit IDs, with the version or branch in a comment. To update one, look up the commit of the new tag in the action's own repository (`git ls-remote https://github.com/<owner>/<repo> 'refs/tags/<tag>*'`; use the `^{}` line if present), read the changes, then replace both the ID and the comment, in every place either workflow uses that action. `dtolnay/rust-toolchain` is pinned to a `master` commit and needs the `toolchain` input.

## CI setup (already configured)

The `homebrew` job uses a read/write SSH deploy key (`HOMEBREW_TAP_DEPLOY_KEY` secret in this repo, public key on `misbeliever/homebrew-tap`). If it ever needs rotating:

```sh
gh-axi secret set HOMEBREW_TAP_DEPLOY_KEY < path/to/private_key
```
