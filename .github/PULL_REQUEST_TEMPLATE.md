<!--
Title: a Conventional Commit, such as "fix(report): retain the last run after a crash". It becomes the squash commit
and the changelog entry; see CONTRIBUTING.md. Mark a breaking change with ! after the type, as in "feat(config)!: ...".

This description is not part of the commit, so make it as thorough as the change needs. These comments are hidden.
-->

## Summary

<!-- What changes and why, from the point of view of players or mod authors where there is one. -->

## Related issues

<!-- "Fixes #123" closes the issue when this merges; "Refs #123" only links it. Delete the section if there are none. -->

## Changes

<!-- The notable changes, one per line, including any to INI keys, output files, events, the SDK or live queries. -->

## Breaking changes

<!--
What breaks and how to upgrade, or "None": renamed or removed INI keys, changed event fields, SDK or live-query
changes. A breaking change also needs ! in the title.
-->

None

## Testing

<!--
Tests added or run, and anything checked by hand, such as a run in a game (name it, and its version and mods where
relevant). Say what you could not verify.
-->

## Checklist

- [ ] The title follows Conventional Commits ([CONTRIBUTING.md](https://github.com/steelshot/panicbox/blob/main/CONTRIBUTING.md#title))
- [ ] New behaviour and bug fixes are covered by tests or a harness scenario
- [ ] Documentation is updated where needed (README, `docs/`, CONTRIBUTING.md, the generated INI comments)
- [ ] Generated files are up to date (`cargo xtask header`, `cargo xtask events-doc`)
- [ ] Breaking changes are marked with `!` in the title and described above
