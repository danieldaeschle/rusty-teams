### Summary

<!-- 2-4 sentences: which area, what this PR changes, why. Link the issue if there is one: "Closes #123" when this PR finishes it, "Part of #123" otherwise.
     Then one row per visible change, as a user sees it:

| Situation | Before | After |
|---|---|---|
| Switching chats while writing | The draft is lost | The draft stays |
-->

<!-- Every change to UI code: one shot of the changed area, taken with demo data (`cargo run -p app -- --demo` or `scripts/headless-shot.sh`), never a real account.
     Embed it as ![what it shows](https://github.com/user-attachments/assets/...). No visible change? Tick the box and say why. -->

- [ ] No visible change:

<!-- On which systems does the app change for the user? `all`, a list such as `Linux, macOS`, or `none` for a refactor or test. Nothing else on the line. The platform labels come from this line.
     Needed for a change under crates/ or vendor/. Any other change: delete the line. -->

Affects: PLATFORMS

---

<details><summary>Review</summary>

<!-- At least two independent reviews of the diff (see AGENTS.md). One line per review (what ran it), then one line per finding: fixed, or not fixed and why. -->

</details>

<details><summary>Tests</summary>

<!-- Ran: the commands and manual checks that ran. Not run: what you could not run, e.g. Windows-only code without a Windows build.
     Fill in the line below: the app version (Settings → Help) or nightly, and the OS with its version: `Linux (Fedora 43)`, `Windows 11` or `macOS 26`. "Linux" alone is not enough.
     A change under crates/ or vendor/ without it goes back to draft and is not reviewed. Any other change: delete the line. -->

Tested: APP_VERSION on OS_AND_VERSION

</details>

<details><summary>Problem</summary>

<!-- Only without an issue. What is wrong or missing, when a user hits it (steps or when/then), what should happen instead. -->

</details>

<details><summary>AI model</summary>

<!-- Which tool and model wrote the change, e.g. "Claude Code, Opus 4.5" or "Copilot, GPT-5". "None" if written by hand. -->

</details>
