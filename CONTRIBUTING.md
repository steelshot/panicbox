# Contributing

Thank you for helping. Bug reports and feature requests go to
[GitHub issues](https://github.com/steelshot/panicbox/issues); for a larger change, open an issue first so the approach
can be agreed before you write it. A crash or hang report is most useful with the bundle from `Panicbox\reports\`
attached; bundles redact usernames, the profile folder and the computer name by default. Report security
vulnerabilities privately through
[GitHub's private vulnerability reporting](https://github.com/steelshot/panicbox/security/advisories/new), never in a
public issue or pull request.

Contributions are accepted under the project's licence, [AGPL-3.0-only](LICENSE), except in `crates/panicbox-sdk`,
which is [MIT-licensed](crates/panicbox-sdk/LICENSE) so that closed-source mods can use it.

## Development

### Requirements

- Windows x64. The test harness loads the plugin into a real Windows process; the code also cross-builds from Linux,
  but cannot be tested there.
- Stable Rust (edition 2024) with the `x86_64-pc-windows-gnu` target, which `.cargo/config.toml` selects.
- A 64-bit MinGW-w64 toolchain, for example [WinLibs](https://winlibs.com/).
- [cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install --locked cargo-about --features cli`), only
  to run the release packaging locally.
- [actionlint](https://github.com/rhysd/actionlint) and [zizmor](https://github.com/zizmorcore/zizmor), only when
  changing `.github` workflows or composite actions.

No game installation is needed: the harness is its own test process.

### Checks

Run the same checks as CI from the workspace root:

```powershell
cargo fmt --all -- --check                                    # cargo fmt --all to fix
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo xtask header --check                                    # cargo xtask header to regenerate after SDK changes
cargo xtask events-doc --check                                # cargo xtask events-doc to regenerate
cargo xtask harness                                           # release build, then the harness in each configuration
actionlint                                                    # after workflow changes
zizmor --offline .github                                      # after workflow changes
```

### Generated files

- `crates/panicbox-sdk/include/panicbox.h` is generated from the SDK crate by `cargo xtask header`; edit the Rust
  source, never the header.
- `docs/events.md` is generated from `docs/events.schema.json` by `cargo xtask events-doc`; edit the schema, never the
  Markdown.
- The PNG artwork in `docs/images` is rendered from the SVG sources next to it; see
  [the README](README.md#layout) for how to render them.

## Pull requests

Pull requests are squash-merged into a single commit whose message is the pull request's **title** alone.
[Release Please](https://github.com/googleapis/release-please) reads those titles to choose the next version and
write the changelog, so the title follows a fixed format. The **description** is for review and stays on the pull
request, so it can be as long as the change needs.

### Title

Titles follow [Conventional Commits](https://www.conventionalcommits.org/), and the `PR Title` check enforces it:

```text
<type>[(<scope>)][!]: <description>
```

| Type                                               | For                                            | Release |
|----------------------------------------------------|------------------------------------------------|---------|
| `feat`                                             | A new feature                                  | minor   |
| `fix`                                              | A bug fix                                      | patch   |
| `perf`                                             | A performance improvement                      | patch   |
| `revert`                                           | Reverting an earlier change                    | patch   |
| `docs`, `refactor`, `test`, `build`, `ci`, `chore` | Everything that does not change what users run | none    |

- The description starts with a lower-case letter and does not end with a full stop. Write it for players and mod
  authors: `feat`, `fix`, `perf` and `revert` titles become changelog entries.
- A scope is optional, for example `fix(report): retain the last run after a crash`.
- `!` after the type or scope marks a breaking change, such as a renamed INI key or a changed event field:
  `feat(config)!: rename the Watch section to Watchpoints`. Before 1.0, a breaking change bumps the minor version.

### Description

The [template](.github/PULL_REQUEST_TEMPLATE.md) asks for a summary, related issues, the notable changes, breaking
changes and how the change was tested, followed by a short checklist. Its comments explain each section and are hidden
once the pull request is opened. `Fixes #123` in the description closes the issue when the pull request merges.

### Tests and checks

New behaviour and bug fixes come with tests: unit tests in the crate, or a harness scenario in
`crates/panicbox-harness` and its checks in `xtask` when the behaviour only shows up inside a running process. A change
to an event or its fields updates `docs/events.schema.json`, then regenerates `docs/events.md` with
`cargo xtask events-doc`; the harness validates every event it produces against the schema. CI runs only what a pull
request affects:

- **Rust code, Cargo files, `docs/games.md`, the event documentation, the Windows setup and the packaging script**:
  formatting, clippy, workspace tests, the generated header and event documentation, the integration harness and the
  release packaging, on Windows. The full list of paths is in [`.github/workflows/ci.yml`](.github/workflows/ci.yml);
  documentation and artwork changes skip this job.
- **Always**: workflows are linted with actionlint and audited with zizmor.
- **Code scanning**: CodeQL analyses the Rust code and the workflows.

Before a pull request can merge, `CI Passes` and `PR Title` must pass, CodeQL must report no errors and no security
alerts of high or critical severity, and every review conversation must be resolved.

### Dependencies

Renovate opens dependency pull requests through the Mend Renovate GitHub App and never merges them itself. Updates
wait three days after publication; fixes for known vulnerabilities skip the wait.

| Update                                         | Title              | Release |
|------------------------------------------------|--------------------|---------|
| Crates, and the weekly `Cargo.lock` refresh    | `chore(deps): …`   | none    |
| Actions and CI tools                           | `ci(deps): …`      | none    |
| Any dependency with a known vulnerability      | `fix(security): …` | patch   |

## Releases

Release Please keeps one release pull request open with the next version, the lockfile and the changelog. Merging it
runs the rest of the release workflow:

```mermaid
flowchart LR
    merge["Release PR merged"] --> draft["Draft release<br/>and v* tag"]
    draft --> build["Build and harness<br/>on Windows"]
    build --> zips["Plugin and CLI ZIPs<br/>with SHA-256 files"]
    zips --> vt["VirusTotal scan<br/>(optional)"]
    vt --> publish["Publish the<br/>GitHub release"]
    publish --> nexus["Mirror to Nexus Mods<br/>(optional)"]
```

The release is built from the release commit, after checking that it is on `main`, and runs the full harness before anything is attached. Creating
the tag with the draft lets Release Please find the previous release while a draft is still unpublished. Releases are
not code-signed.

| ZIP                                      | Contents                                                                         |
|------------------------------------------|----------------------------------------------------------------------------------|
| `Panicbox-<version>-windows-x64.zip`     | `Panicbox.asi`, `LICENSE`, `THIRD-PARTY-LICENSES.txt`, `README.md`, `SOURCE.txt` |
| `Panicbox-CLI-<version>-windows-x64.zip` | `panicbox.exe`, `LICENSE`, `THIRD-PARTY-LICENSES.txt`, `SOURCE.txt`              |

Each ZIP has a `.sha256` file next to it. `THIRD-PARTY-LICENSES.txt` lists the licences and copyright notices of
the crates compiled into that binary; cargo-about generates it from `.github/about.toml` and `.github/about.hbs`,
and fails the packaging if a crate's licence is missing or not in the accepted list.

### Recovering a failed release

If building or uploading fails, leave the release in draft and re-run the failed jobs in the original run. Every job can
be re-run safely: publishing checks an already-public release instead of failing, and the plugin and the command-line
tool are mirrored to Nexus Mods by separate jobs, so a re-run never uploads one of them twice. A new run does not
necessarily report the existing draft as newly created, and a re-run uses the workflow file of the original run, so a
release that needs a workflow fix has to be finished by hand.

### Repository setup

Maintainers only. Each part is off until its settings exist, so a fork runs CI without any of them.

#### Release App

The release pull request and tags are created by a repository-scoped GitHub App, so that they trigger CI:

1. Create or install a GitHub App with **Contents**, **Issues** and **Pull requests** set to **Read and write**.
2. Add its private key as the Actions secret `RELEASE_APP_PRIVATE_KEY` in the `release` environment, restricted to
   `main`.
3. Add its client ID as the repository Actions variable `RELEASE_APP_CLIENT_ID`. This turns the release workflow on, so
   set it last.
4. If tag creation is restricted, allow the App to create `v*` tags.

#### VirusTotal

With the secret `VIRUSTOTAL_API_KEY` set in the `release` environment, both ZIPs are uploaded to VirusTotal before
publishing, and the release notes get badges linking each analysis by SHA-256. A failed or stalled upload only leaves
the badges out.

#### Nexus Mods

The upload action can only add versions to existing Nexus files, so upload the first version of each file by hand:
the plugin as a main file and the command-line tool as an optional one. Nexus may quarantine the command-line tool for
review because it is an executable. Then set:

| Setting                 | Where                          | Value                                                     |
|-------------------------|--------------------------------|-----------------------------------------------------------|
| `NEXUSMODS_MOD_ID`      | Repository variable            | The mod's unique ID, not the per-game number in its URL   |
| `NEXUSMODS_FILE_ID`     | `nexus` environment variable   | The plugin file's ID, from its **Advanced** view          |
| `NEXUSMODS_CLI_FILE_ID` | `nexus` environment variable   | The command-line tool file's ID                           |
| `NEXUSMODS_API_KEY`     | `nexus` environment secret     | A Nexus Mods API key                                      |

Restrict the `nexus` environment to `main`. Setting `NEXUSMODS_MOD_ID` turns the mirror on: after the GitHub release
is published, each ZIP is uploaded by its own job as a new version of its file, and the previous version is archived. The plugin
becomes the primary mod-manager download, the mod version is updated, and the release notes, without links, are added
to the Nexus changelog.
