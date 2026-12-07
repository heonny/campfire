# Changelog

## Unreleased

## 0.3.0 - 2026-12-07

### Added

- **Git pull** in a project's right-click menu fast-forwards its working
  directory (`git pull --ff-only`) and shows the result in a banner. When the
  repository needs credentials that no credential helper or SSH key supplies,
  the banner says so instead of prompting.

## 0.2.0 - 2026-12-03

### Added

- Project groups: choose **+ → New group** to select projects to start together.
  - The group's play button starts its stopped members.
  - Optionally open one member's log when the group starts.
  - Click the group name to fold or expand it; right-click to edit or ungroup.
  - Groups are saved in `servers.toml`; older configs load unchanged.
- The log pane header shows a labeled **Restart** button when there is room.
- The pane status reads **Ready** once a server's port answers, and
  **Restarting** while a restart waits for the old process.

### Fixed

- Start and stop are disabled while a restart is pending, so a second launch
  can no longer race the restart.
- Starting a project whose port another project is still starting on is
  refused with a message instead of colliding.
- The pane header shows the running process's port rather than the edited
  config's.

## 0.1.1 - 2026-11-25

### Added

- Show the app version and commit hash in the help dialog.

- Fill the project name and default launch command when selecting a folder.
  - Node: prefer `dev`, then `start`, using the detected npm, pnpm, Yarn, or Bun runner.
  - Gradle: suggest `bootRun` or `run` without requiring a Spring Boot preset;
    prefer the platform's local wrapper and fall back to `gradle` on PATH.
  - Rust: detect Cargo binaries, respect `default-run` and `autobins`, and offer
    a binary picker when the default is ambiguous.
  - Go: suggest `go run .` for modules with an unconditional root main package.
- Show guidance when no default can be determined or several project types coexist.
- Preserve manually edited commands and existing saved configurations during detection.

### Fixed

- Ignore commented-out Gradle plugins and plugin declarations with `apply false`
  when deriving task suggestions.
- Detect ports held by IPv6 or wildcard listeners, such as the JVM's `*:8080`.
  Previously a start could pass the port check while the old server still held
  the port, and the server was reported ready immediately.
- Restart waits for the old server to release its port before relaunching,
  instead of failing when a build tool such as Gradle is still shutting the
  app down.
- Keep the log visible after jumping to the bottom; the pane could render blank.

### Scope

- Registration reads local files only; it does not execute project code, install
  dependencies, or automatically select ports or environment files.
- Recursive workspace/module discovery, custom Gradle tasks and plugin aliases,
  Cargo feature activation, and conditional or nested Go entry points require
  manual configuration.
