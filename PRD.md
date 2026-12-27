# Contributor privacy review

## Problem

A public repository that handles private messages and native release inputs needs a way to catch accidental uploads before contributors push.

## User story

As a contributor, I want to inspect my staged paths without running the Windows helper or contacting any service.

## Acceptance criteria

- Exit successfully for documentation, source files and example configuration names.
- Flag private environment files, key containers, binary payloads and diagnostics regardless of letter case.
- Handle nested paths, whitespace and deletion of previously tracked files.
- Print the affected paths without reading their contents.
- Provide offline tests with no package installation.

## Scope

This change covers contributor checks and review guidance. It leaves application behavior, licensing, hosting and release decisions unchanged.
