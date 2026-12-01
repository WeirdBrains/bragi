# Releasing Bragi

Bragi releases with the shared [Weird Brains](https://weirdbrains.com) release script, vendored as
`scripts/weirdnet_release.py` and configured in `release.toml`. Never edit the vendored copy.

## Steps

1. On a clean, pushed `main`, with `CARGO_TARGET_DIR` exported to a scratch directory:
   `python3 scripts/weirdnet_release.py --dry-run "Title" "Added: ..."`, then without `--dry-run`. It runs
   the checks, commits `release: vX.Y.Z`, tags `vX.Y.Z` and pushes `main` and the tag in one push.
2. The tag starts `.github/workflows/release.yml`, which builds every platform on GitHub-hosted runners
   and uploads the files as workflow artifacts. Download them into `dist/`:
   `gh run download RUN -D dist/ && find dist -mindepth 2 -type f -exec mv -t dist/ {} +`.
3. Check every file for build-machine paths and other private details before uploading.
4. `python3 scripts/weirdnet_release.py github X.Y.Z` creates the GitHub release with the files and a
   `SHA256SUMS`, and `python3 scripts/weirdnet_release.py assets X.Y.Z` checks it.
5. Update `packaging/arch/bragi-bin` (`pkgver`, `_ver`, both tarballs' sha256 from `SHA256SUMS`,
   `.SRCINFO`) and `packaging/nix/release.json`, then
   `python3 scripts/weirdnet_release.py taur X.Y.Z --dry-run` and again without `--dry-run`.
6. Bump `latestVersion` in `site/lib/site.dart` and push; check https://bragi.weirdbrains.com/download/.

## What each platform gets

| Platform | Files | Signing |
| --- | --- | --- |
| Linux x86_64, ARM64 | `tar.gz`, `zip`; `deb`, `rpm`, Arch `pkg.tar.zst` as `bragi` (desktop entry, icons) and `bragi-standalone` (binary only); TAUR `bragi-bin`; Nix flake (`bragi`, `bragi-standalone`). Built with the on-device engine (`on-device`); the tarballs and zips bundle the LGPL ffmpeg | none |
| macOS (Apple Silicon only) | `Bragi.app` in a `zip` and a `dmg`; the bare binary in a `tar.gz`; both bundle the LGPL ffmpeg (`Contents/Helpers`, beside `bragi`). Built with the on-device engine (`on-device`, llama.cpp with Metal) | ad-hoc only, not notarized |
| Windows x86_64, ARM64 | standalone `exe` and `zip`; per-user `msi` and a `setup.exe` built with WiX 7; the zip and installers bundle the LGPL ffmpeg beside `bragi.exe`. Built with the on-device engine (`on-device`; llama.cpp with MSVC on x86_64, clang-cl on ARM64) | none |
| Android | one `apk` per ABI; an `aab` when the release key is set. Built with the on-device engine (llama.cpp, static libc++) | release key from the `BRAGI_ANDROID_*` secrets, else the debug key (`*-debug-signed.apk`) |
| iOS | unsigned `ipa` for AltStore, SideStore or Sideloadly. Built with the on-device engine (llama.cpp with Metal) | none in CI (you sign it with your own Apple ID); TestFlight builds are made by hand, see [TestFlight](#testflight) |

The BSDs are not built: the desktop shell uses GPUI, which does not build there yet, and the phone app is
Flutter.

## WiX

The Windows installers use WiX Toolset 7, which is licensed under the Open Source Maintenance Fee EULA v1.1
(https://docs.firegiant.com/wix/osmf/). [Weird Brains](https://weirdbrains.com) LLC accepted it on 2026-11-12, so every `wix`
command passes `-acceptEula wix7`. The WiX CLI MSI is pinned by version and SHA-256 in the workflow.

## Android signing

One RSA 4096 keystore, alias `upload`, valid 10000 days, signs every Android release file. It is the
Google Play *upload* key: enrol the app in Play App Signing, so Google holds the key that signs what
users install and this key can be replaced if it is lost or leaked. It also signs the apks attached to a
GitHub release, which are for sideloading and update only over each other. Play and F-Droid builds carry
their own signatures, so an install from one store is not updated from another.

**Where it is built from.** `app/android/app/build.gradle.kts` reads, in order, `app/android/key.properties`
(`storeFile`, `storePassword`, `keyAlias`, `keyPassword`) or the environment variables
`BRAGI_ANDROID_KEYSTORE` (a path), `BRAGI_ANDROID_KEYSTORE_PASSWORD`, `BRAGI_ANDROID_KEY_ALIAS` and
`BRAGI_ANDROID_KEY_PASSWORD`; with neither it signs with the debug key. `scripts/dist-android.sh` takes the
variables and also makes the `aab` that Play needs. `.gitignore` covers `key.properties`, `*.jks` and
`*.keystore`; none of them is ever committed.

**CI.** The release workflow signs when these repository secrets exist, and otherwise falls back to the
debug key with a notice: `BRAGI_ANDROID_KEYSTORE_BASE64` (the keystore, base64), `BRAGI_ANDROID_KEYSTORE_PASSWORD`,
`BRAGI_ANDROID_KEY_ALIAS` and `BRAGI_ANDROID_KEY_PASSWORD`. The runner's debug key changes between builds,
so a debug-signed apk cannot update an older install.

**The 2026-12-01 key.** SHA-256 of its certificate:
`FC:B7:61:A6:45:5F:3A:33:9A:4F:9A:69:8C:00:49:A0:63:26:55:E1:AD:10:B3:09:96:FF:D5:E8:D1:F3:1F:CC`
(SHA-1 `5B:78:82:8D:B5:92:54:7A:62:95:3A:1D:8B:D0:E4:09:EB:AC:01:BF`). `apksigner verify --print-certs`
on a release apk must show this digest. The keystore is PKCS12, so its store and key password are the same.

**Backing up.** Keep the keystore and its password in at least two private places the repository does not
touch (a password manager and an encrypted offline copy). The release workflow's secrets are not a backup:
GitHub never shows a secret again. Losing the key and Play App Signing together means a new application id.

**Making a key.**

```sh
keytool -genkeypair -keystore bragi-upload.jks -storetype PKCS12 -alias upload \
  -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Bragi, OU=Release, O=Weird Brains LLC, C=US"
keytool -list -v -keystore bragi-upload.jks -alias upload   # SHA-256 to record
base64 -w0 bragi-upload.jks | gh secret set BRAGI_ANDROID_KEYSTORE_BASE64
gh secret set BRAGI_ANDROID_KEYSTORE_PASSWORD
gh secret set BRAGI_ANDROID_KEY_ALIAS
gh secret set BRAGI_ANDROID_KEY_PASSWORD
```

Without `-storepass` keytool asks for the password, so it never lands in shell history; `gh secret set`
asks for each value the same way. (Use `base64 -b 0` on macOS.)

**Rotating.** If the key is compromised or lost: with Play App Signing, ask Play Console (App integrity >
App signing > Request upload key reset) to register a new upload certificate, make a new key as above,
replace the four secrets, and record the new fingerprint here. Sideloaded installs signed by the old key
cannot be updated by apks signed with the new one; they have to be uninstalled first.

**First upload to Play.** Create the app (`org.weirdbrains.bragi`) in Play Console, accept Play App
Signing, upload the `aab` from a release build to an internal testing track, and check the upload
certificate shown there matches the SHA-256 above.

## TestFlight

The iOS app's bundle id is `org.weirdbrains.bragi` and its minimum iOS is 15.0. CI only builds an unsigned
`ipa` for sideloading. A TestFlight build is made by hand, on a Mac whose Xcode is signed in to the Apple
Developer Program team that owns the app:

```sh
BRAGI_APPLE_TEAM_ID=XXXXXXXXXX scripts/testflight-ios.sh archive   # builds and signs, uploads nothing
BRAGI_APPLE_TEAM_ID=XXXXXXXXXX scripts/testflight-ios.sh upload    # also sends it to App Store Connect
```

Needs: Xcode 26 and Flutter; the Rust targets `aarch64-apple-ios` and `aarch64-apple-ios-sim`; a paid
(not "Personal Team") Apple Developer account signed in under Xcode > Settings > Accounts; and an app
record for `org.weirdbrains.bragi` in App Store Connect (My Apps > + > New App). Signing is automatic: the
first run registers the App ID and creates a distribution certificate and profile in that team. The upload
uses the signed-in account and needs no App Store Connect API key. Each upload needs a build number higher
than the last (`BRAGI_IOS_BUILD_NUMBER`, default the number after `+` in `app/pubspec.yaml`).
`ITSAppUsesNonExemptEncryption` is not set in `Info.plist`, so App Store Connect asks the export-compliance
question for each build until it is.

## F-Droid

[packaging/fdroid/org.weirdbrains.bragi.yml](../packaging/fdroid/org.weirdbrains.bragi.yml) is the recipe to submit to [fdroiddata](https://gitlab.com/fdroid/fdroiddata) as `metadata/org.weirdbrains.bragi.yml` (drop the comment header); the store text and icon are in [fastlane/metadata/android/en-US](../fastlane/metadata/android/en-US). It passes `fdroid lint` and `fdroid rewritemeta` (fdroidserver 2.4.6 with fdroiddata's `config/categories.yml`); it has not been through `fdroid build`. F-Droid builds swap [app/lib/src/scanner.dart](../app/lib/src/scanner.dart) for [scanner_none.dart](../app/lib/src/scanner_none.dart) and drop `mobile_scanner` from `pubspec.yaml`, because mobile_scanner reads QR codes with Google ML Kit, which is not free software; those builds pair with a desktop by typed code. Keep both files' API alike. One build per ABI: `--split-per-abi` adds 1000 (armeabi-v7a), 2000 (arm64-v8a) or 4000 (x86_64) to the pubspec build number, which `VercodeOperation` mirrors. Once fdroiddata has the recipe, `AutoUpdateMode: Version` with `UpdateCheckMode: Tags` picks up new tags by itself; add `fastlane/metadata/android/en-US/changelogs/<versionCode>.txt` for each ABI's code in a release that should show notes there. F-Droid signs its builds with its own key unless the builds are reproducible against ours.

## minisign

The `minisign` job signs every release file when the `MINISIGN_SECRET_KEY` and `MINISIGN_PASSWORD` repository secrets are set, and uploads the `.minisig` files as the `bragi-minisign` artifact to attach to the release. Without them it skips with a notice; there is no minisign key yet.
