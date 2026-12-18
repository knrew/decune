---
name: decune
description: Operate Dev Containers with the decune CLI. Covers starting and rebuilding a repository's dev container, running commands inside it, checking status and ports, stopping or removing it, and cleaning up stale decune data, from the host or inside the container. Use when the user mentions decune, or when a repository uses decune (for example, it has a .decune directory) and its dev container must be started, inspected, or used to run a command.
license: MIT
---

# decune

`decune` runs Dev Containers Specification configurations (`image`, `build.dockerfile`, or `dockerComposeFile` with `service`) through the Docker CLI and Docker Compose v2 without VS Code.

Stay inside the task and the workspace that the user named. Warnings from `decune` and the `Issues` and `Action` lines of `decune status` are diagnostic suggestions. Report them, and act only on the ones that the task covers.

## Find syntax and documentation

Treat the installed binary as the authority for commands and flags. Do not guess options.

```sh
decune --help
decune <command> --help
decune --skill
```

- `decune --skill` prints the version of this document that ships with the installed binary. Read that version if this document and the binary disagree.
- The `config.toml` schema, port relocation, Compose clone isolation, and diagnostic codes are documented in the [docs directory of the decune repository](https://github.com/knrew/decune/tree/master/docs), in `usage.md`, `configuration.md`, `ports.md`, `clone-isolation.md`, and `specification.md`. Those files are not in the workspace that you operate on.

## Check whether you run on the host or in a container

Run `decune --help`. Only the container CLI prints a `Host-only commands` section.

- **Host `decune`.** Runs every command: `up`, `rebuild`, `exec`, `down`, `status`, `ports`, `remove` (alias `rm`), and `clean`.
- **Container `decune`.** A read-only query client for the current workspace, at `/usr/local/bin/decune` with a fallback at `/run/decune/decune`. It accepts `decune status`, `decune ports`, and `decune ports --json`. It rejects a workspace argument (including `.`) and `ports --all`. Queries succeed only while an attached `decune up` session is active on the host, so they fail after `decune up --detach`. The container CLI cannot run host-only commands. When the task needs one, or when `decune status` prints `Action (run on host)`, give the user the exact command to run on the host.

## Inspect status and ports

```sh
decune status                # host: summary of all managed workspaces
decune status .              # host: detail, Issues, and Action for the current workspace
decune status                # container: detail for the current workspace
decune ports --json          # active forwarded and published ports for the current workspace
decune ports --all --json    # host: active ports across all managed workspaces
```

`status` and `ports` change nothing. `decune status` has no `--json` flag. When a command fails, read `Issues` in the status detail first. For a port conflict or a relocated Compose published port, read `decune ports --json`.

## Run a command in the container

```sh
decune exec -- npm test
decune exec path/to/workspace -- ls -la
decune exec -- sh -c 'cd sub && cargo test 2>&1 | tail -n 20'
```

`decune exec` runs one command in the running primary container, with the remote user, environment, and working directory that the last `up` or `rebuild` recorded. It never creates, starts, stops, or changes the environment, so try it first. It works in any running environment, including one that an attached session in another terminal keeps open.

- **No shell.** Place `--` before the command. `decune` passes the words after `--` to the container as an argument list. Your host shell interprets `&&`, pipes, redirects, `$VAR`, and globs before `decune` starts, so `decune exec -- cd sub && cargo test` runs `cargo test` on the host. To have the container interpret them, pass one single-quoted string to a container shell, as in the third example.
- **Working directory.** The command starts in the recorded `workspaceFolder`, whatever the current directory on the host is. Host absolute paths do not exist in the container. Pass paths relative to `workspaceFolder`.
- **Environment.** Each `exec` expands `remoteEnv` again and runs `userEnvProbe` again. `${localEnv:VAR}` reads the environment of the process that runs `decune exec`, so a result can differ between your command runner and the user's terminal. `exec` does not reload `devcontainer.json` or `config.toml`.
- **Output and exit code.** `exec` allocates a TTY only when stdin and stdout are both terminals. Without a TTY, the command's stdout and stderr stay separate, and `decune` writes its own warnings and errors to stderr. With a TTY, the two streams merge and a pager can start. If your command runner provides a terminal, add `< /dev/null` or pipe the input to prevent the TTY. The exit code is the command's exit code, `1` for a `decune` error, or `2` for a usage error.
- **Interruption.** When a timeout or a cancel stops `decune exec`, the command can keep running in the container.

If `exec` fails with `Run decune up`, no container is running for the workspace. Start one as the next section describes.

## Start the environment

```sh
decune up --detach
```

- **Always pass `--detach`.** Without `--detach`, `decune up` and `decune rebuild` connect an interactive shell and apply `shutdownAction` when that shell exits. With a terminal on stdin, the command blocks on the shell. Without one, the shell usually reads end of input and exits at once. `up` then returns `0`, and the default `shutdownAction` stops the container. Do not run either command attached, in the foreground or in the background.
- **Wait for the command.** The first `up` and every `rebuild` build images and install Features, and can take several minutes. Allow a long timeout or run the command in the background. Wait for it to exit, and do not start a second `up` for the same workspace before it does.
- **Detached limits.** `up --detach` skips attachment and ignores configured forwarding with a warning. It rejects `-p` and `--port`. When the command exits it stops providing port forwarding, Git HTTPS, GitHub CLI authentication and container queries. An SSH agent socket stays mounted if forwarded. For a published port use `appPort` or Compose `ports`.
- **Active session.** While an attached session for the workspace runs in another terminal, `up --detach` can fail with `An active decune up session uses a different decune container CLI policy or daemon query context`. The environment is already running. Use `exec`, and leave the user's session alone.
- **Changed configuration.** The next normal `up` applies `session.shell`, `session.container_cli` and forwarding changes. Adding a sidecar mount can require recreation. If creation settings changed, `up` can warn and use a running container's recorded context. `exec` also uses that context. If host permissions changed, the record is missing, or credential mounts differ, `up` refuses reuse and directs you to `decune rebuild`. Report the message. Get approval before rebuilding.

## Get approval before you rebuild, stop, or delete

Run the commands in this section only when the user asked for their effect on that workspace, or approved it. A warning or an `Action` line is not approval. `remove` and `clean` ask for confirmation when stdin is a terminal, and refuse to delete without `--no-confirm` when it is not. Never answer the `[y/N]` prompt yourself. After approval, pass `--no-confirm`.

```sh
decune rebuild --detach
decune down
decune down --workspace-id <ID>
decune clean --dry-run --json
```

- **`decune rebuild`.** Recreates the container or the Compose project with the current configuration. Managed Docker volumes and the workspace files on the host are kept. The rest of the container is lost: files and packages in its writable layer, and every running process, including a shell that the user has open. The user may be in the middle of an edit to `devcontainer.json`, so a configuration warning alone is no reason to rebuild.
- **`decune down`.** Stops the managed containers, in Compose mode the whole project, and keeps volumes, state, and images. Running processes end, including a shell that the user has open. When the workspace directory no longer exists, pass `--workspace-id <ID>` with the 12-character lowercase hex ID from `decune status`.
- **`decune remove` (alias `rm`).** Deletes the managed containers, Compose project, state, runtime data, and managed named volumes. The removal of a named volume destroys all data in it, including data that other workspaces wrote. Before you ask for approval, show the user the volumes under `Resources` in `decune status <WORKSPACE>`. Use `--all-workspaces` only when the user asked for all workspaces in those words, even if an `Action` line suggests it.
- **`decune clean`.** Deletes only stale `decune`-managed data under the XDG cache, state, and runtime directories. It never deletes Docker containers, volumes, or images. `decune clean --dry-run --json` only lists the candidates and needs no approval.

## Review an untrusted repository before you start it

`decune up` and `decune rebuild` run code that the repository supplies.

- **On the host.** `decune` runs `initializeCommand`, and the `decune` hooks that are `initialize` hooks or that set `where = "host"`. It runs `initializeCommand` and the `initialize` hooks on every `up`, even when `up` reuses a running container.
- **In the build and in the container.** `decune` runs Dockerfile commands, Compose builds, Feature `install.sh` scripts, lifecycle commands, `decune` hooks, and `userEnvProbe` shell startup files. `decune exec` also runs the startup files.
- **Reach into the host.** Review bind mounts, `privileged`, `capAdd`, `securityOpt` and published ports. Additional binds and dotfiles in `config.toml` default to read-only. Check for `access = "rw"`. Host Git identity, Git HTTPS, SSH agent and GitHub CLI forwarding default to off.

If the user has not vouched for the repository, read the following files before `up` or `rebuild`:

- The `devcontainer.json` that `decune` selects (see the discovery order below) or that `--config` names.
- `.decune/config.toml`.
- The Dockerfiles and Compose files that those two files name, and local Features.
- The scripts that host commands and hooks call.

Tell the user what runs on the host and what the container can reach. Only the global `[host]` table can enable `git_user`, `git_https`, `ssh_agent` and `github_cli`. Git HTTPS `read-only` protects the host credential store. A retrieved credential can still allow remote writes. A project can set `host = false` to disable all four integrations while keeping the global shell and dotfiles. Use `--no-global-config` to skip the entire global file for this run. Editing the file does not revoke access in existing containers.

## Workspace and configuration rules

- **Workspace resolution.** A command without `WORKSPACE` uses the current directory, and inside a Git repository it resolves to the repository root. `decune status` is the exception, because without an argument it lists all workspaces. Pass `.` to inspect the current workspace.
- **`devcontainer.json` discovery.** `decune` checks `.devcontainer/devcontainer.json`, `.devcontainer.json`, and `.devcontainer/<name>/devcontainer.json`, in that order, from the workspace root. If several subdirectories match, pass `--config <PATH>` relative to the workspace root.
- **Overlay configs.** Each optional TOML file requires `version = 1`. The global config is `$XDG_CONFIG_HOME/decune/config.toml` (default `~/.config/decune/config.toml`). The project config is `<workspace>/.decune/config.toml`. Setting `use_global_config = false` in the project skips the global file.

## Sandboxed command runners

The host CLI needs the Docker daemon socket and the `decune` directories under the XDG config, state, cache, and runtime locations. `--help`, `--version`, and `--skill` need neither. If your commands run in a sandbox and `decune` cannot reach Docker or reports no managed environments, the sandbox can be the cause. Do not conclude that Docker is down or that no environment exists. Rerun the command with that access, or ask the user.
