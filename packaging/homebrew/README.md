# Homebrew Packaging for `purr`

`purr` v3 is a standalone Rust binary built with `cargo install *std_cargo_args` and requires no runtime dependencies (`zsh`, `fzf`, `perl`, and `osc52_copy` are no longer needed).

Every tagged GitHub Release (`v*`) automatically attaches a ready-to-submit `purr.rb` formula with the exact tag URL and source tarball SHA256 filled in, and includes the `brew bump-formula-pr` one-liner in the release notes.

## Upgrading `homebrew-core` for `v3.0.0` (v2 → v3 rewrite)

Because `v3.0.0` switches the build system from Zsh/`make` to Rust/`cargo` and removes the `fzf`/`perl` dependencies, submit a one-time formula PR updating `Formula/p/purr.rb` in [`Homebrew/homebrew-core`](https://github.com/Homebrew/homebrew-core):

1. Tag and push `v3.0.0` on `google/purr`, then wait for the **Release** workflow (`.github/workflows/release.yml`) to finish.
2. Download the generated `purr.rb` artifact from the `v3.0.0` GitHub Release.
3. Fork/clone `Homebrew/homebrew-core` (or open your local tap at `$(brew --repository homebrew/core)`), replace `Formula/p/purr.rb` with the downloaded `purr.rb`, and verify locally:

   ```bash
   brew install --build-from-source Formula/p/purr.rb
   brew test purr
   brew audit --strict --online purr
   ```

4. Commit with message `purr 3.0.0` and open a PR against `Homebrew/homebrew-core`.

## Subsequent releases (`v3.x.y`)

Once `v3.0.0` is in `homebrew-core`, future releases can be bumped in one command using the snippet printed in each GitHub Release's notes:

```bash
brew bump-formula-pr \
  --url="https://github.com/google/purr/archive/refs/tags/vX.Y.Z.tar.gz" \
  --sha256="<SOURCE_TARBALL_SHA256>" \
  purr
```
