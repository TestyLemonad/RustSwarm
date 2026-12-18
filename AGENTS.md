# Agent instructions

## Project overview

RustSwarm is a native desktop dashboard for authorized Minecraft test environments. Keep changes consistent with the existing Rust codebase and workflows, and do not weaken the project's authorization and safety guidance.

## Documentation is part of every change

- For **every change**, review and update both `README.md` and `CHANGELOG.md` before finishing. Keep the README accurate for users (features, behavior, configuration, build/run steps, and release instructions). Add a concise entry under `## [Unreleased]` in the appropriate Keep a Changelog category (`Added`, `Changed`, `Fixed`, `Removed`, or `Security`).
- Do not skip either file because a change appears small or internal. If a document genuinely needs no textual change, still review it and make sure its existing content remains accurate; do not add empty or misleading changelog entries.
- For a release, move the relevant entries from `[Unreleased]` into a versioned section in `CHANGELOG.md`, update `version.json` to the same version, and ensure release notes describe the changes users will see.

## Validation

- Run `git diff --check` before completing work.
- Run the relevant Rust checks/tests for code changes when the environment permits. Report checks that could not be run.
- Review the final diff and confirm both required documentation files are current.

## Pull requests

- At the end of each task, open a pull request or update the task's existing pull request with all changes. Do not finish with unpushed work or without an open PR.
- Work only on the current Arena branch. Push changes to that branch and use `gh` to create or update the pull request against `main`; never create or switch to another branch.
