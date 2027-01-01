# Contributing to Pulsar

Thanks for taking the time to contribute! :tada::+1:

## Issues

- Use the bug report form for bugs. New features start as a proposal, see [GOVERNANCE.md](https://github.com/aphelionhq/.github/blob/main/GOVERNANCE.md).
- Report security problems privately, see [SECURITY.md](SECURITY.md).
- Closed issues are locked after 30 quiet days. Open a new one if the problem comes back.

## Pull requests from the community

The rules follow Chatwoot, except for the branch name.

1. Fork the repository and cut a branch from `develop`, named `PLR-<number>/<type>-<description>`. Use the issue number with at least three digits, for example `PLR-097/fix-contact-labels`.
2. Write your commits the way you like. They are squashed when we merge.
3. Give the pull request a [Conventional Commits](https://www.conventionalcommits.org/) title, for example `fix(widget): reject forged visitor tokens`. It becomes the commit on `develop`.
4. Open it against `develop`, fill in the template, and link the issue with `Fixes #123`.
5. Add a test that fails without your change. CI must pass.

A maintainer reviews and squash merges. After 30 idle days a pull request gets the `stale` label, but we do not close it automatically.

## Maintainers

Maintainers follow [`docs/github/`](docs/github/) for commits, branches and releases, with the hooks in `.githooks/` installed.
