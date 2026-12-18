# Ops Toolbox

A small native app for macOS and Linux for everyday DevOps chores, written in Rust with [Slint](https://slint.dev). No Electron, no web view.

## Features

**AWS profiles**
- Lists the profiles in `~/.aws/config` with their login status, and logs in again from the app.
- Sets the profile used by new terminals through an env file.
- Adds (SSO or access key), renames and deletes profiles. Both AWS files are backed up to `*.ops-bak` before any change.

**Kubernetes**
- Shows the contexts in your kubeconfig, flags EKS and production ones, and sets the default context.
- Only the `current-context` line is rewritten; the rest of the file is left byte for byte.

**Tunnels** (port forwards live on the Kubernetes page, SSM tunnels on the AWS page)
- `kubectl port-forward` to a service or pod.
- AWS SSM port forwarding to an RDS database (or any host) through an EC2 bastion.
- Namespaces, services, pods, instances and databases are scanned for you (read-only) and picked from lists.

**Cloudflare (read-only)**
- Dashboard for the last 7 days: Worker requests and errors, domain traffic, R2 storage.
- One tab per service (domains and their DNS records, Workers, Pages, D1, R2, KV, Queues, Tunnels), each with its charts. A tab is fetched when you open it; Refresh fetches again.

**Languages:** English (default) and Vietnamese, switched from the sidebar.

## Download

Get the latest build from [Releases](https://github.com/tamnt1707/evup-ops-toolbox/releases). Versions follow [Semantic Versioning](https://semver.org).

| File | System |
|---|---|
| `…-macos-arm64.zip` | Mac with Apple Silicon |
| `…-macos-x64.zip` | Intel Mac |
| `…-linux-x64.tar.gz`, `…-linux-arm64.tar.gz` | Linux (built on Ubuntu 22.04) |

The builds are not notarized. On macOS, after unzipping:

```bash
xattr -dr com.apple.quarantine "Ops Toolbox.app"
```

On Linux the Cloudflare token is kept in `~/.config/ops-toolbox/cloudflare-token` (readable only by you) instead of a keychain.

## Releasing

Set `version` in the workspace `Cargo.toml`, commit, then push the tag `v<version>`. CI tests, builds and publishes the release; a version with a suffix (`1.2.0-rc.1`) is marked as a pre-release.

## Requirements

- macOS or Linux, and a recent stable Rust toolchain to build from source
- [AWS CLI v2](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html) for the AWS features
- `kubectl` for Kubernetes tunnels
- `session-manager-plugin` for SSM tunnels:

```bash
brew install --cask session-manager-plugin
```

## Build and run

Run from source:

```bash
cargo run -p ops-gui
```

Build `target/bundle/Ops Toolbox.app` (unsigned):

```bash
cargo xtask bundle
```

## Use the selected AWS profile in your terminal

Add this line to `~/.zshrc`:

```sh
source "$HOME/.config/ops-toolbox/env"
```

The app writes `AWS_PROFILE` to that file. Terminals that are already open keep their old value.

## Cloudflare token

Create a **Custom Token** at <https://dash.cloudflare.com/profile/api-tokens> with *Read* permissions only:

| Scope   | Permissions |
|---------|-------------|
| Account | Account Settings, Account Analytics, Workers Scripts, Cloudflare Pages, D1, Workers R2 Storage, Workers KV Storage, Queues, Cloudflare Tunnel |
| Zone    | Zone, DNS, Analytics |

Paste it into the Cloudflare page. It is stored in the macOS Keychain, never in a file. Do not use the Global API Key. A missing permission only affects the part of the page that needs it.

### Or use a command line login

Instead of a token you can connect with [Wrangler](https://developers.cloudflare.com/workers/wrangler/) or the newer [Cloudflare CLI (`cf`)](https://developers.cloudflare.com/cf/). The tool must be installed (`npm install --global wrangler` or `npm install --global cf`; the app offers to run that for you). An existing login is reused; otherwise your browser opens.

| | Token | Wrangler | cf |
|---|---|---|---|
| Resource lists | yes | what the login allows | yes, except Tunnels |
| Charts | yes | what the login allows | yes, through `cf analytics sql` |

These logins can also write to your account. The app only reads with them.

## What the app touches

| Path | Access |
|------|--------|
| `~/.aws/config`, `~/.aws/credentials` | read; written only when you add, rename or delete a profile |
| kubeconfig (`$KUBECONFIG` or `~/.kube/config`) | read; `current-context` written when you set a default |
| `~/.config/ops-toolbox/` | env file, saved tunnels, UI language |
| Keychain | the Cloudflare token |
| `wrangler` / `cf` | only when you connect with them: `list` commands, `auth` token/status/login |

Secrets in `~/.aws/credentials` are never stored or displayed by the app.

## Project layout

```
crates/core        shared errors, command runner, atomic writes, i18n
crates/aws         profiles, login, resource scans, profile editing
crates/k8s         kubeconfig and resource scans
crates/tunnel      tunnel definitions and process management
crates/cloudflare  read-only Cloudflare API client
crates/app         UI-independent application logic
crates/gui         Slint bindings and the binary
ui/                Slint views
lang/              translations (English is the source text)
xtask/             app bundling
```

## Development

```bash
cargo test --workspace
```

Tests use temporary directories, fake `aws`/`kubectl` scripts and a local fake HTTP server; they never touch your real configuration.

UI strings are written in English. Wrap Slint strings in `@tr(...)` and add the Vietnamese text to `lang/vi/LC_MESSAGES/ops-gui.po`; in Rust use `tr!("English", "Tiếng Việt")`.

## License

[Apache License 2.0](LICENSE). See [NOTICE](NOTICE).

The user interface is built with [Slint](https://slint.dev), used under its Royalty-free license:

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
