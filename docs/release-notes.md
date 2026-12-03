Campfire 0.2.0 adds project groups for starting several servers together.

- **Project groups.** Choose + → New group to select projects that start together with one play button. A group can open one member's log on start, folds by clicking its name, and is edited or ungrouped from its right-click menu.
- The log pane shows **Ready** once a server's port answers and **Restarting** while a restart is pending; start and stop wait until the restart finishes.
- Two projects can no longer start on the same port at once.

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
