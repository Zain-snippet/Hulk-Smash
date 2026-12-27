# Security and privacy

## Report a concern privately

On GitHub, check the repository Security tab for **Report a vulnerability**. If unavailable, request a private contact from the owner without describing the finding publicly. Include the commit, affected component, expected behavior and impact. Use synthetic examples.

Never attach session tokens, private messages, clipboard contents, diagnostics from real users or third-party installers. If a credential has been exposed, revoke it with the issuer promptly and notify the maintainer privately.

## Before approving a release

- Confirm users can see when input handling is active, limit it to the intended interaction and stop it immediately.
- Verify sign-out clears stored session information and stops background requests.
- Check diagnostics for message contents, credentials and personal information.
- Document third-party binary origins and distribution rights.
- Exclude monitored environments from testing. Resolve capture and consent concerns with the owner before distribution.

These are review requirements. No version is certified by this document.
