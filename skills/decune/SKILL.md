---
name: decune
description: Run and inspect Dev Containers from the command line with the decune CLI. Use when starting, rebuilding, executing commands in, inspecting, stopping, or removing a repository dev container with decune, or when checking decune status and ports from the host or inside a container.
license: MIT
---

# decune

`decune` runs Dev Containers Specification configurations (`image`, `build.dockerfile`, or `dockerComposeFile` with `service`) through the Docker CLI and Docker Compose v2 without VS Code.

## Discover syntax and documentation

Treat the installed binary as the authority for commands and flags. Do not guess options.

```sh
decune --help
decune <command> --help
```

For `config.toml` schemas, port relocation, Compose clone isolation, and diagnostic codes, refer to the documentation in the [decune repository](https://github.com/knrew/decune) (`docs/usage.md`, `docs/configuration.md`, `docs/ports.md`, `docs/clone-isolation.md`, and `docs/specification.md`).

## Check host versus container context

If you are unsure whether you are running on the host or inside a dev container, run `decune --help`.

- **Host `decune`.** Manages the full lifecycle (`up`, `rebuild`, `exec`, `down`, `status`, `ports`, `remove`, `rm`, and `clean`).
- **Container `decune`.** Located at `/usr/local/bin/decune` with a fallback at `/run/decune/decune`. It is a read-only query client fixed to the current workspace. For queries, it supports only `decune status`, `decune ports`, and `decune ports --json`. It rejects workspace arguments, `ports --all`, and all host-only commands. Queries work only while an attached `decune up` session is active on the host, and fail in detached mode or after that session exits.

## Core host workflow

Inspect state before mutating an environment.

```sh
decune status                     # summary of all managed workspaces
decune status .                   # detail, issues, and suggested action for current workspace
decune ports --json               # active forwarded and published ports for current workspace
decune ports --all --json         # active ports across all managed workspaces
```

`decune status` has no `--json` flag.

### Start and run commands non-interactively

Plain `decune up` attaches an interactive shell and blocks until that shell exits. For non-interactive agent workflows, start detached and run commands with `exec`.

```sh
decune up --detach
decune exec -- npm test
decune exec path/to/workspace -- ls -la
```

- **Detached mode limits.** When `decune up --detach` finishes, the `decune` host daemon stops. Manual and automatic port forwarding, Git HTTPS `host-helper`, and GitHub CLI (`gh`) token forwarding do not stay active, and container-side `decune` queries are rejected in detached mode. SSH agent forwarding still works through the host socket bind mount. For detached port publishing, use `appPort` or Compose `ports`, because `-p` and `--port` fail with `--detach`. If the task requires host-daemon features, keep an attached `decune up` session running in a separate persistent terminal.
- **`exec` contract.** Always place `--` before the container command. `decune exec` runs with the remote user, working directory, and environment recorded by the last `up` or `rebuild`. It does not start a stopped container, run lifecycle commands or hooks, apply `shutdownAction`, or reload modified config files. When stdin or stdout is not a TTY, `exec` skips TTY allocation and keeps command stdout separate from stderr (`decune` warnings and errors go to stderr). Exit code matches the container command, with `1` for `decune` errors and `2` for usage errors.

### Apply configuration changes and stop

```sh
decune rebuild --detach
decune down
decune down --workspace-id <ID>
```

- **Configuration changes.** When config changes while a container is running, `decune up` warns and reuses the running container without applying changes. When the container is stopped or the Compose primary `service` changed, `decune up` exits with an error and requires `decune rebuild`. `decune rebuild` recreates the container or Compose project while keeping managed Docker volumes.
- **Stopping an environment.** `decune down` stops managed containers while keeping volumes, state, and images. Pass `--workspace-id <ID>` with the 12-character lowercase hex ID from `decune status` when the workspace directory no longer exists.

## Workspace and configuration rules

- **Workspace resolution.** Omitting `WORKSPACE` uses the current directory and resolves to the Git repository root inside a Git repository. `decune status` is the exception because no argument lists all workspaces. Pass `.` to inspect the current workspace.
- **`devcontainer.json` discovery.** `decune` checks `.devcontainer/devcontainer.json`, `.devcontainer.json`, and `.devcontainer/<name>/devcontainer.json` in that order from the workspace root. If multiple subdirectories match, pass `--config <PATH>` relative to the workspace root.
- **Overlay configs.** Optional TOML configs layer on top of `devcontainer.json`. Global config lives at `$XDG_CONFIG_HOME/decune/config.toml` (default `~/.config/decune/config.toml`, skipped with `--no-global-config`), and project config lives at `<workspace>/.decune/config.toml`.

## Safety and destructive operations

- **Untrusted repositories.** `decune up` can run Dockerfile commands, Compose builds, Feature `install.sh` scripts, lifecycle commands, `decune` hooks, and `userEnvProbe` shell startup files. `decune exec` also runs `userEnvProbe` shell startup files. Inspect `.devcontainer/`, Compose files, and local Features before running `up` on an untrusted repository, and restrict or disable credential forwarding.
- **No silent destructive flags.** On non-TTY stdin, `decune remove` (or `decune rm`) and `decune clean` fail without `--no-confirm` when removal candidates exist. Never pass `--no-confirm` without explicit user approval.
- **Volume data loss.** `decune remove` deletes managed containers, Compose projects, state, runtime data, and managed named volumes. Removing a named volume permanently deletes all data inside it, including data shared with other workspaces. Inspect `decune status <WORKSPACE>` before asking to remove an environment.
- **Stale data cleanup.** `decune clean` removes only stale `decune`-managed XDG data and never deletes Docker containers, volumes, or images. Preview candidates first with `decune clean --dry-run --json`.

## Troubleshooting

- Run `decune status <WORKSPACE>` and follow its `Issues` and `Action` lines (or `Action (run on host)` inside a container).
- If `decune exec` reports a missing or stopped container, start it with `decune up --detach`.
- If `decune up` or `decune exec` warns about unapplied configuration changes, run `decune rebuild --detach`.
- For port conflicts or Compose published port relocation, inspect `decune ports --json` or `decune ports --all --json`.
