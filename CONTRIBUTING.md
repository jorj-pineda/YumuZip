# Contributing to YumuZip

Thanks for helping make YumuZip fast and easy to use. One maintainer reviews
changes. A clear bug report, a fix for one problem or a test of someone else's
pull request goes a long way.

## Start with the problem

[Search open and closed issues](https://github.com/jorj-pineda/YumuZip/issues?q=is%3Aissue)
and [pull requests](https://github.com/jorj-pineda/YumuZip/pulls) first.
If someone is already working on it, add a reproduction or test their branch.
Say which operating system you used and what happened.

For a new bug, include your OS, app version or commit, the shortest steps
that reproduce it, what you expected and what happened instead. For a
performance issue, tell us what was open or playing, how you measured it
and how long you waited. Remove account details, sign-in codes, cookies
and tokens from logs and screenshots.

**Small fixes for obvious bugs can go straight to a pull request.** For a
feature, redesign, new setting, architecture change, dependency or additional
platform, open an issue first and wait for the maintainer's agreement.
Explain who runs into the problem and give an example. A good default or
shortcut may solve it without another setting. Unapproved changes in these
areas will be closed.

## Set up your fork

1. Install the [build prerequisites](README.md#run-from-source).
2. [Fork YumuZip](https://github.com/jorj-pineda/YumuZip/fork) and replace
   `YOUR-USERNAME` below with your GitHub username.

```sh
git clone https://github.com/YOUR-USERNAME/YumuZip.git
cd YumuZip
git remote add upstream https://github.com/jorj-pineda/YumuZip.git
git fetch upstream
git switch --no-track -c fix/queue-focus upstream/main
cargo run --locked
```

Use a short branch name starting with `fix/`, `feat/`, `docs/` or `chore/`.
The example above uses a hypothetical queue fix. You can browse and search
without signing in. Testing playback in the window requires Premium.

## Where changes belong

- [Views](src/ui/) draw state and return actions. The [app](src/app.rs)
  applies them after drawing. A click should take effect immediately and
  stay visible while work finishes.
- The [backend](src/backend.rs) handles network requests. The
  [player](src/player.rs) handles streaming and audio. Keep network, disk
  access and decoding off the UI thread.
- Keep platform-specific changes behind Rust's `cfg` checks. If a change
  could affect resource use, measure memory and idle CPU before and after
  with the same view open.

YumuZip stays native and streams for listening. Embedded browsers, Electron,
WebViews, telemetry, hosted backends, audio downloads or exports and ways
around paid features, DRM or region restrictions are out of scope.

## Check your change

Add a focused regression test where practical. Run the same checks as CI
from the repository root.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Fix the cause of a failure. Keep existing tests and lints intact.

## Open a pull request

Keep each pull request to one problem, including its tests and documentation.
Leave unrelated cleanup for another change. Make small commits with plain
[Conventional Commit](https://www.conventionalcommits.org/) titles such as
`fix(queue): keep focus on the selected song`.

For agents working in this repository, [AGENTS.md](AGENTS.md) also requires
`/sol-loop` approval before pushing. Put
`Reviewed with sol-loop: N rounds with GPT-6.2 Sol. Sol verdict: approved`
just above the model and tool disclosure, using the actual round count.

Push your branch with `git push -u origin HEAD`, then open a pull request
against `jorj-pineda/YumuZip` on `main`. Fill in the [template](.github/PULL_REQUEST_TEMPLATE.md).

- Link the agreed issue or explain why a small fix needs none.
- Describe how you reproduced the problem and what changed when you tried
  the same steps again. Distinguish platforms tested from those only compiled.
- For UI changes, attach before and after screenshots in both light and dark
  themes. Include a short recording for motion or timing changes. Upload
  evidence to the pull request and keep it out of the repository.
- AI assistance is welcome. Understand and verify every line. Name the model
  and tool at the end of the pull request description.

## During review

Push follow-up fixes to the same branch. Keep it mergeable with `main`.
A conflicting pull request with no activity for seven days may be closed.
Keep at most three pull requests open at once, including drafts.

Be kind and give reviewers time. Repeated pings, arguing over closed changes
or flooding the project with automated submissions can lead to a block.

## Forks and branding

The [MIT license](LICENSE) covers the source. If you distribute a fork,
use your own name and icon and make clear that it is unofficial. See the
[third-party notices](THIRD_PARTY_NOTICES.md) before adapting code.

YumuZip is independent of Google and YouTube. Keep their names and logos
out of the app name, icon and branding.
