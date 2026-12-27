# Contributing

Branch from current main. Keep each pull request focused on one behavior. Include the reason for the change, tests run, skipped checks and any change in what users can see or control.

## Before opening a pull request

From the repository root, stage only the intended files and run:

```sh
git diff --cached --check
node --test check-staged.test.mjs
node check-staged.mjs
git diff --cached
```

The local check examines staged names, including rename destinations. It skips deletions. It flags environment files, common key containers, Windows binaries and diagnostic dumps. An empty .env.example template is allowed by name. Review its contents yourself.

If a path is flagged, use `git restore --staged -- "path"` to remove it from the index while keeping your working copy. Replace private examples with synthetic fixtures. Review the diff again.

The check does not scan file contents, history or unstaged edits. It does not build or test the Windows application. See [SECURITY.md](SECURITY.md) for handling sensitive findings.
