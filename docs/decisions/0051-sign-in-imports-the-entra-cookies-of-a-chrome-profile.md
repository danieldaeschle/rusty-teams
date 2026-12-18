---
status: proposed
date: 2026-12-18
superseded-by:
---

# ADR 0051: The sign-in can start from the Entra cookies of a Chrome profile

## Context

On Linux and macOS the app signs in through its own browser profile (ADR 0003), so a user already signed in to Microsoft 365 in Chrome signs in once more, with password and MFA. #304 asks to attach to the everyday profile instead; that gives the app the whole profile and is in the backlog. Chrome 136+ refuses remote debugging on the default user data folder, and a profile folder cannot be opened while the user's Chrome holds it.

Options were: attach to the everyday browser (#304), decrypt the cookies and set them over CDP (needs the keyring or Keychain secret of each brand), or copy the encrypted cookie rows of the Entra sign-in hosts into the app's profile.

## Decision

`--import-sign-in <profile folder>` copies the rows of `login.microsoftonline.com`, `.login.microsoftonline.com` and `.microsoftonline.com` from the profile's `Cookies` database into the account's work sign-in profile, replacing the rows of those hosts there, and exits. Nothing else is read into the app's profile. The rows stay encrypted: Chromium on Linux and macOS encrypts them with one key per browser brand, so they work when the source profile belongs to the same browser as the sign-in browser. The import runs only while neither the app nor a browser on the sign-in profile runs, and refuses a cookie database of another schema version. The source is read from a copy in a private temporary folder, with its rollback journal.

## Consequences

- A user signed in in Chrome starts the app signed in, without a second MFA prompt, when the tenant accepts the session in another browser profile.
- ADR 0003's "the everyday profile is never touched" still holds for writes: the everyday profile is only read, once, on the user's request.
- Cookies of another brand cannot be decrypted by the sign-in browser and the sign-in asks as before. The import does not check the brand; its message names the sign-in browser.
- A session that conditional access binds to a device or browser ends in the normal sign-in.
- Windows is left out: WebView2 signs in there, and Chrome 127+ binds its cookie key to Chrome.
- Personal accounts (`login.live.com`) and Firefox sign-in browsers are not covered.
