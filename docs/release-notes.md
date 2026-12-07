Campfire 0.3.0 adds Git pull to the project menu.

- **Git pull.** Right-click a project and choose Git pull to fast-forward its working directory (`git pull --ff-only`). The result appears in a banner. If the repository needs credentials that no credential helper or SSH key supplies, the banner says so instead of prompting. A pull that runs longer than 60 seconds is stopped.

See CHANGELOG.md for the full list.

### Downloads

- **macOS Apple Silicon (arm64), macOS 11 or later:** extract the ZIP and move `bundle/Campfire.app` to Applications.
- **Windows x64:** extract the ZIP and run `campfire.exe`.
- A compatible graphics adapter is required. Intel Mac binaries are not included.
- These binaries are not Developer ID signed/notarized (macOS) or Authenticode signed (Windows). The operating system may block or warn on first launch.
- `SHA256SUMS.txt` contains checksums for both downloads.

### Verification

The release workflow runs formatting checks, Clippy, and tests on both platforms before publishing. Builds use the committed Cargo.lock and Rust 1.96.1.

### Maintainers

Before the next release, update Cargo.toml, Cargo.lock, CHANGELOG.md, and these notes, and commit them. Then push the matching `v<version>` tag to build and publish. The workflow reads these notes from the tagged commit, so notes committed after the tag are not used. A manual workflow run builds and uploads artifacts without publishing a release.
