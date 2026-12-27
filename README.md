# Hulk-Smash

Hulk-Smash is a Windows x64 project with a Rust installer, a desktop helper and a WebView2 interface for account administration and direct messages.

## Review the project

| Area | Start here | Review question |
| --- | --- | --- |
| Windows application | [Cargo.toml](Cargo.toml) and [src/lib.rs](src/lib.rs) | What runs on the device? |
| Shared settings | [src/shared.rs](src/shared.rs) | Which local resources and external services are involved? |
| Client | [docs/index.html](docs/index.html) and [docs/app.js](docs/app.js) | Where are session data and messages handled? |
| Release inputs | [build.rs](build.rs) | Which third-party files need a provenance check? |

The source includes global input handling, screen capture exclusion and detection of LockDown Browser. Review these behaviors and obtain informed consent before any testing. Keep testing separate from exams, monitored sessions and real accounts.

## Contribute

Start with the [contributor guide](CONTRIBUTING.md). The repository checks run offline with Git and Node.js 22 or newer. They require no installer, account or production connection.

```sh
node --test check-staged.test.mjs
node check-staged.mjs
```

For private reports, see [SECURITY.md](SECURITY.md).

## Project details

- **Repository** [Zain-snippet/Hulk-Smash](https://github.com/Zain-snippet/Hulk-Smash)
- **Target** Windows 10 or 11 on x86-64
- **Rust** Edition 2024, minimum version 1.85 as declared in Cargo.toml
- **Version** The manifest declares 0.1.0. Release readiness requires separate verification.
