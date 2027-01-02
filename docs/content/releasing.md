---
title: Releasing
description: Versioning, release notes, the GitHub workflows, what each release carries, and the secrets they need.
---

## Workflows

| Workflow | Runs on | Does |
| --- | --- | --- |
| **CI** (`ci.yml`) | every push to `main` and every pull request | Lints the workflow files; checks the formatting of the server, lints it (`clippy`) and tests it (`cargo test`), and runs its TLS handshake tests on Alpine; builds the client, checks its types, lints and tests it, and checks that every manifest carries the version from `VERSION`; holds the server to the parity scenarios; checks that the third-party notices are those of the dependencies; fetches the browser policy translations as a release does. |
| **Pre-release** (`prerelease.yml`) | every push to `main` | Builds everything, including the mobile apps, and publishes a GitHub pre-release named after the short commit SHA with all the artifacts attached. Where the iOS build did not finish, it goes out without the iOS app and says so. Nothing is uploaded to a store. |
| **Release** (`release.yml`) | by hand from the Actions tab, or every pushed version tag | Refuses to run unless the tag matches `VERSION`, `release-notes/<VERSION>.md` exists, the commit is on `main`, and the VPN gateway image of that version is published; then builds everything, uploads the mobile apps to TestFlight and the Google Play internal track, and publishes a stable GitHub release with the notes as its body. |
| **Server executables** (`server-binaries.yml`) | called by Pre-release and Release, or by hand from the Actions tab | Builds the server as a static executable for x86_64 and ARM64. |
| **Mobile** (`mobile.yml`) | called by Pre-release and Release, or by hand from the Actions tab | Builds the signed IPA, APK, and AAB. Uploads to the stores only when the `upload` input is set, which the Release workflow does and a manual run can. |
| **Docs** (`docs.yml`) | every push to `main` and every pull request | Builds this site, checks every link and anchor, and (on `main`) deploys it to GitHub Pages. CI's `cargo test` verifies the Settings Reference is current. |
| **VPN gateway image** (`vpn-image.yml`) | pushes to `main` and pull requests that change `vpn/` or the server's VPN or Kubernetes code, and pushes that change `VERSION` | Tests the gateway image and, on `main`, publishes it as `sealskin-vpn:main`; the push that brings a new `VERSION` also publishes it under that version and as `latest`. |

Beside these, **Live** runs the server and gateway images on a Docker engine,
**Mobile Unsigned Validation** builds the apps without signing them,
**BrowserStack** tests the encrypted handshake in real browsers, and
**Fuzz**, **CodSpeed**, **Snyk**, and **SonarQube Cloud** check the code. None
of them publishes a build.

## Cutting a release

1. Set the new version in `VERSION` (for example `0.4.0`).
2. Read `release-notes/0.4.0.md` through, which each change has written its line
   into, and give it its lead. It becomes the body of the GitHub release,
   so it is user-facing: what changed, what to do when upgrading.
3. Regenerate the [Settings Reference](settings.md) if settings changed, and
   update the [documentation](development.md#this-documentation) for anything
   user-visible.
4. Merge to `main` and let CI and the pre-release run. The pre-release is the
   release candidate: its extension zips, APK, and IPA are what you test.
5. Cut the release as described below, with the version as the tag (`0.4.0`).

The Release workflow checks the tag against `VERSION`, the notes file, that
the commit is on `main`, and that `sealskin-vpn:<VERSION>` is in the registry
first, so a mismatch fails before anything is tagged, built, or uploaded. The
**VPN gateway image** workflow publishes that image, and moves its `latest`,
from the push that brings the new `VERSION`: wait for it before cutting the
release, since sessions on a VPN profile and sessions on
[networks of their own](start.md#a-network-for-each-session) need the image.

Releases are cut by running the
[Release](https://github.com/selkies-project/sealskin/actions/workflows/release.yml)
workflow from the Actions tab, **Run workflow** with **Use workflow from** on
`main` and the tag, or by pushing the tag. A run releases the commit it
started from: a new tag is created on it once the checks pass, and a tag that
already exists has to be on it, so an earlier commit's tag is released by a
run started from that tag. The `latest` input decides the "Latest" badge:
`auto` and `always` give it to the release, and `never` holds it back for a
fix to an older series.

The "Latest" badge is also the release LinuxServer.io's image builds, since
that image takes `releases/latest`, so a fix to an older series released with
`never` reaches no image. The stores refuse a build number they already have,
so a release the stores already received fails at the upload.

### What a release carries

| Asset | Built by |
| --- | --- |
| `sealskin-chrome-v<VERSION>.zip`, `sealskin-firefox-v<VERSION>.zip` | `browser_extension/build.sh` |
| `sealskin-v<VERSION>.apk`, `sealskin-v<VERSION>.ipa` | `mobile/build.sh` and the iOS job |
| `sealskin-server-v<VERSION>-linux-x86_64.tar.gz`, `sealskin-server-v<VERSION>-linux-aarch64.tar.gz` | `server-binaries.yml`: the server built static in Alpine's musl toolchain on a runner of each architecture, packaged with `client/dist/ui`, `template_schema.yml`, the browser policy translations, and `THIRD-PARTY-NOTICES.txt` beside it; what the container image runs |
| `sealskin-ui-v<VERSION>.tar.gz` | `tar` of `client/dist/ui` |

### Stores

* **Chrome Web Store and Firefox Add-ons** submissions are manual: upload the
  zips from the release. A store release is only needed when the shell
  itself changed (manifest, bridge protocol, background script), because the
  UI ships with the server.
* **TestFlight and Google Play** receive every stable release automatically
  from the Mobile workflow, and any manual run with `upload` ticked.
  Promotion from TestFlight and from the internal track to production is
  done in App Store Connect and the Play Console.

The store build number is the commit count on the branch plus an offset, so
it only ever goes up across workflows; the iOS marketing version is
`2.<build>` and is deliberately independent of `VERSION`. Both are derived in
the Mobile workflow's first job.

## Secrets

The Mobile workflow needs these secrets, kept in the repository's `release`
environment, which admits `main` and the tags:

| Secret | Used for |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | Signing the APK and AAB. Without them `build.sh` produces a debug-signed APK. |
| `PLAY_SERVICE_ACCOUNT_JSON` | Uploading the AAB to the Google Play internal track. |
| `IOS_DIST_CERT_P12`, `IOS_DIST_CERT_PASSWORD`, `IOS_PROVISIONING_PROFILE` | The Apple Distribution certificate and the App Store provisioning profile for the bundle id. The workflow verifies that the profile was issued against that certificate. |
| `APPSTORE_KEY_ID`, `APPSTORE_ISSUER_ID`, `APPSTORE_PRIVATE_KEY` | The App Store Connect API key used by `altool` to upload the IPA. |

The Docs workflow needs GitHub Pages enabled with **GitHub Actions** as the
source; it uses the built-in `GITHUB_TOKEN`. Pre-release and Release need
`contents: write` to create releases, and hand the secrets above to the Mobile
workflow. CI uploads its coverage with `CODECOV_TOKEN`. The VPN gateway image
workflow needs `packages: write`.

## Release notes

`release-notes/<VERSION>.md` is required for a stable release and is written
by hand, a line with each change as it lands. Keep the tone of the existing
notes: a short lead on what the release means for someone running SealSkin,
then **Upgrading** whenever an operator or a user has to do something,
**Security**, **New**, and **Fixes**, as far as there is something for each.
