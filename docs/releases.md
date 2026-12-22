# macOS releases and updates

[Build or install Nib](../README.md#get-started) to try the app locally.

## Build a macOS bundle

Run these commands from the repository root on macOS.

```sh
scripts/bundle-app.sh              # Build dist/Nib.app
scripts/bundle-app.sh --install    # Install in /Applications or ~/Applications
scripts/bundle-app.sh --dmg        # Also build dist/Nib-<version>.dmg
scripts/bundle-app.sh --universal  # Include Apple Silicon and Intel
scripts/bundle-app.sh --no-build   # Reuse target/release/nib
```

For a universal build, install both targets with
`rustup target add aarch64-apple-darwin x86_64-apple-darwin`. Use
`--universal` with a build so the script can combine the two binaries.

The bundle is ad-hoc signed and ships without notarization. For distribution
without Gatekeeper friction, configure Developer ID signing and submit
packages through Apple's notarization service before describing a release as
notarized. Never commit signing identities, private keys, or notarization
credentials. Bundling regenerates
the app icon if `packaging/AppIcon.icns` is missing. Run
`scripts/make-icon.sh` to regenerate it from [AppIcon.svg](../packaging/AppIcon.svg).
The README uses [NibLogo.svg](../packaging/NibLogo.svg).

## Publish a GitHub release

The [CI workflow](../.github/workflows/ci.yml) checks formatting, runs Clippy and
tests, and builds macOS packages on Apple Silicon and Intel runners. CI runs
on pushes to `main`, release tags, and manual runs on those refs. Successful
builds verify the packaged DMG and ZIP contents, signature, architecture, version
and font notices before uploading them as the `Nib-macos-arm64` and
`Nib-macos-x86_64` workflow artifacts for 14 days.

To publish a [GitHub Release](https://github.com/dereknguyen269/nib-code/releases),
set the version in `nib/Cargo.toml`, update `Cargo.lock` to match, and push
the commit. Tag that commit with a matching `v` tag. These commands use
`0.1.0` as an example.

```sh
git tag v0.1.0
git push origin v0.1.0
```

After both builds and their checks succeed, the workflow uploads four packages
(`Nib-0.1.0-macos-arm64.dmg`, `.zip`, and the corresponding `x86_64` files) and
`SHA256SUMS`, then publishes the release with generated notes. Tags must match the app
version exactly. Versions such as `0.2.0-beta.1` publish as prereleases.
The workflow authenticates with GitHub’s automatic token.

To retry a failed release, rerun the workflow for the same tag or select
the tag in **Actions → CI → Run workflow**. The workflow can resume an
existing draft. Use a new version tag for a new build after publishing.

## In-app updates on macOS

On macOS, choose **Nib → Check for Updates…** in the system menu bar.
Standard builds offer to open GitHub Releases in your browser. To install
updates directly from the menu, first install an updater-enabled build in
Applications. Sparkle verifies the signed update feed and download, then
handles installation and relaunch.

To package updates, extract an official [Sparkle distribution](https://github.com/sparkle-project/Sparkle/releases)
(version 2.9 or later) on a Mac with both Rust targets installed. Generate a
dedicated signing key in your login Keychain and set the deployment values:

```sh
export NIB_SPARKLE_DIR=/absolute/path/to/extracted/Sparkle
export NIB_UPDATE_KEY_ACCOUNT=nib-updates
"$NIB_SPARKLE_DIR/bin/generate_keys" --account "$NIB_UPDATE_KEY_ACCOUNT"
export NIB_UPDATE_PUBLIC_KEY="$("$NIB_SPARKLE_DIR/bin/generate_keys" --account "$NIB_UPDATE_KEY_ACCOUNT" -p)"
export NIB_UPDATE_FEED_URL=https://downloads.example.com/nib/appcast.xml
scripts/package-update.sh
```

The script produces a universal ZIP and its signed `appcast.xml` under
`dist/updates/<version>/`. Publish the ZIP beside the feed at the configured
HTTPS location, then publish `appcast.xml`. Both files must be accessible to every installed
app without GitHub credentials.
Keep the same feed URL and signing key for future updates. Bump the version in
`nib/Cargo.toml` for each update and update `Cargo.lock` to match. Preserve a
secure backup of the private key. Only the public key goes into the app.

Before publishing an update, test it on a Mac by installing an older
updater-enabled build, pointing both builds at the same staging feed, and
checking for updates with a document open. The regular GitHub Actions packages
use the default bundling configuration. Build and publish signed update feeds
separately with the script above.
