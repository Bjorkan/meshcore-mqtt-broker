# Release notes template

An AI agent (for example Claude Code) writes the release notes for every
release from the merged pull requests. This file tells it how, and gives the
shape of the result. Maintainers review the draft before publishing.

## How the agent writes the notes

1. **Find the range: always compare against the latest release.** The
   starting point is the latest published release
   (`gh release view --json tagName --jq .tagName`), and the notes cover
   exactly what changed between it and the new release commit
   (`git log <latest-release>..<release-commit>`). Do not compare against an
   older release, a branch or `main`, and do not repeat changes that an earlier
   release already listed. **The only exception is v1.0.0**, the first
   release: there is no earlier release, so its notes cover everything up to
   the release commit. Every release after it, starting with the one after
   v1.0.0, describes only what changed since the latest release.
2. **Collect the changes.** List every PR merged to main in that range
   (`gh pr list --state merged --base main --search "merged:>=<date>"`, then
   check each against `git log <latest-release>..<release-commit>`). Read each PR's title,
   description and changed files, not only the title. Group Renovate and other
   dependency PRs into one line unless one fixes a vulnerability.
3. **Decide what is breaking** using the definition below. When unsure, treat
   it as breaking and say why: a missed breaking change costs operators far
   more than an extra warning.
4. **Find new contributors.** Anyone whose first merged PR to this repository
   is in the range since the latest release (`gh pr list --state merged --author <login> --limit 1
   --search "sort:created-asc"`). Exclude bots such as Renovate. For the
   first release, list every human contributor.
5. **Write for operators**, in plain language: what changed for them and what
   they must do. Link to the docs. Cite PRs as `#123`. Never include secrets,
   JWTs, private hostnames or production configuration.
6. **Fill in the template** below, delete sections that do not apply (but
   always keep "Breaking changes", writing "None." when there are none) and
   replace every placeholder, including `X.Y.Z` and `<latest-release>`.
7. **Hand the draft to a maintainer.** It is published with
   `gh release create vX.Y.Z --target main --title "vX.Y.Z" --notes-file notes.md --draft`,
   reviewed on GitHub, then published.

## What is a breaking change

A change is **breaking** when someone who upgrades without changing anything
can end up with a broker that does not start, refuses something it used to
accept, or behaves differently for their clients. In this project that
includes:

- **Configuration:** a setting is removed or renamed, its default changes in a
  way that alters behavior, its validation becomes stricter, or the config file
  is read from a different place.
- **MQTT clients and observers:** a topic, payload rule, error code
  (`AUTH_*`, `PUBLISH_*`), SUBACK/CONNACK result, authentication rule or
  token policy changes what an existing client sees.
- **Access control:** an account can see or publish less (or more) than before
  with the same policy.
- **Deployment:** image tags, the container user, ports, mounts, the health
  check or required environment change.
- **Data flow:** something that used to be delivered, stored, forwarded to an
  integration or logged no longer is, or the reverse.

Not breaking: new optional settings whose default keeps the old behavior, new
features you have to turn on, bug fixes that make the broker match its
documented behavior (call out notable ones as fixes), internal refactoring,
tests and documentation.

### How to handle a breaking change

Every breaking change gets one bullet under "Breaking changes" with four parts:

1. **What changed**, in one sentence an operator understands.
2. **Who is affected:** which deployments or clients notice it (for example
   "deployments that set `MESHCORE_*` variables").
3. **What happens if they do nothing:** the broker fails to start, a client is
   refused, data stops arriving, and so on.
4. **What to do:** the exact config change, command or client change, with a
   link to the docs. If there is a setting that keeps the old behavior, name it.

If the steps must happen in a particular order, also add them to "Upgrade
notes". A major version (`X` in `X.Y.Z`) should carry breaking changes;
a minor or patch release should not, unless it fixes a security problem, and
then the notes must say so plainly.

---

## Template

```markdown
## Summary

<One or two sentences: what this release is about and who should upgrade.>

## ⚠️ Breaking changes

- **<What changed> (#123):** <who is affected>. <what happens if they do
  nothing>. **Action:** <what to do>. See [<doc>](<link>).

<Or "None.">

## Upgrade notes

1. Save the current config file and image reference (see [rollback](https://github.com/Bjorkan/meshcore-mqtt-broker/blob/main/docs/deployment.md#upgrades-and-rollback)).
2. <step>

## ✨ New features

- **<Feature> (#123):** <what it does, how to turn it on>. See [<doc>](<link>).

## 🐛 Fixes

- <What was wrong and what operators notice now> (#123).

## 🔒 Security

- <Vulnerability fixed or boundary hardened, and whether action is needed> (#123).

## 📦 Dependencies

- <Notable updates; otherwise "Routine dependency updates (#123, #124)".>

## Container images

Multi-architecture (AMD64, ARM64) images, each digest scanned and smoke-tested:

| Registry | Image |
| --- | --- |
| Docker Hub | `bjorkan/meshcore-mqtt-broker:X.Y.Z` |
| GHCR | `ghcr.io/bjorkan/meshcore-mqtt-broker:X.Y.Z` |

`latest`, `X.Y` and `X` move to this release only if it is the newest in that
line. See [image tags](https://github.com/Bjorkan/meshcore-mqtt-broker/blob/main/docs/deployment.md#image-tags).

## New contributors

- @<login> made their first contribution in #123

## Full changelog

https://github.com/Bjorkan/meshcore-mqtt-broker/compare/<latest-release>...vX.Y.Z

<For v1.0.0 only, which has no earlier release: https://github.com/Bjorkan/meshcore-mqtt-broker/commits/v1.0.0>
```
