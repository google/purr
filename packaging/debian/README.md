# Debian Packaging for `purr`

`purr` builds native `.deb` packages for Debian and Ubuntu (`amd64` and `arm64`) using [`cargo-deb`](https://github.com/kornelski/cargo-deb).

## Installing a prebuilt `.deb`

Download the `.deb` matching your architecture from the [GitHub Releases](https://github.com/google/purr/releases) page and install it with `apt`:

```bash
sudo apt install ./purr_*.deb
```

`adb` is listed as a recommended dependency (`Recommends: adb`), so `purr` can also be installed on headless machines for inspecting offline logcat files without requiring Android platform tools.

## Building a `.deb` locally

1. Install `cargo-deb`:

   ```bash
   cargo install cargo-deb --locked
   ```

2. Build the package for your host architecture:

   ```bash
   cargo deb
   ```

   The generated package is written to `target/debian/purr_<version>-1_<arch>.deb`.

3. Optional: cross-build an `arm64` `.deb` on `x86_64` Linux:

   ```bash
   sudo apt-get install -y gcc-aarch64-linux-gnu
   rustup target add aarch64-unknown-linux-gnu
   CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
     cargo build --release --locked --target aarch64-unknown-linux-gnu
   cargo deb --no-build --no-strip --target aarch64-unknown-linux-gnu
   ```

   > Note: On an `x86_64` host without `arm64` multiarch `apt` repos, `dpkg-shlibdeps` cannot resolve `depends = "$auto"` for `aarch64`. Either build on a native `arm64` host or temporarily replace `depends = "$auto"` with `depends = "libc6"` in `[package.metadata.deb]` (as `.github/workflows/release.yml` does automatically).

## Package metadata

Debian package metadata is configured in `[package.metadata.deb]` in `Cargo.toml` and automatically built during tagged releases in `.github/workflows/release.yml`.
