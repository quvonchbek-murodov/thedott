# thedott.dev

A free Mac terminal for people who work with coding agents and servers. It shows what your agents are doing and what
they changed, and keeps your servers and their files in the same window.

![A terminal with three agent sessions, and the changes that one of them made](site/images/window.webp)

## What it does

**Coding agents**

- The sidebar shows whether Claude Code, Codex, Gemini CLI, Qwen Code or OpenCode is working, done or waiting for you.
- Review what an agent changed in its last turn, comment on lines, discard files, go back to an earlier turn, and commit.
- Give each task its own Git worktree, so that several agents can work on one project, and see early which
  of them would conflict.
- Let an agent on your Mac look around on a server, or change something there only after you have allowed the command.
- Run a check such as `make test` whenever an agent has changed something.
- Search and resume past conversations, and read a recap of what happened while you were away.
- Write long prompts and commit messages in the app's editor, whenever a program asks for `$EDITOR`.
- Quit or update the app while agents and connections go on, and find everything as you left it.

**Servers**

- Save SSH hosts in folders, and browse and edit files on a server like local ones.
- See load, disks, services, open ports, certificates and what is easily missed, with nothing installed on the server.
- Get asked before a risky command runs on a host, a cluster or an AWS profile that you mark.
- Run one command on many hosts, and see which of them answers differently.

**When something breaks**

- See what has changed on a server lately: restarts, packages, settings, services, containers and logins.
- Read any log with levels, times and counts, and group messages that say the same.
- Check how an address answers, from your Mac and from a server.
- Copy a timeline of what you and your agents ran, for the report afterwards.

**Docker, Kubernetes and Terraform**

- See which containers and pods have a problem, and why, also in your other clusters.
- Read a saved Terraform plan with what is deleted or replaced first.
- Follow the checks of a pull request, and send a failed job to your agent.

Buttons put commands at the prompt. You read them and press Return yourself.

The [documentation](site/docs/index.html) covers everything, including keyboard shortcuts.

## Build it

You need a Mac with Apple silicon and macOS 26, Apple's command line tools, Python 3 and a current stable
[Rust](https://rustup.rs).

```sh
make run      # Builds the app and opens it
make install  # Copies it to /Applications
```

| Command | What it makes |
| --- | --- |
| `make build` | The app, in `build/thedott.dev.app` |
| `make dist` | A disk image with its checksum |
| `make site` | The website with the disk image, ready to upload |

The app isn't notarized by Apple. macOS may refuse to open a copy that was downloaded. System Settings, Privacy &
Security, Open Anyway allows it.

## Work on it

| Folder | What is in it |
| --- | --- |
| `crates/core` | Everything without a window: SSH, files, Git, agents, Docker, Kubernetes |
| `crates/app` | The app, built with [GPUI](https://www.gpui.rs): views, sessions and the terminal |
| `site` | The website and the documentation |
| `dev` | Scripts for building, and for the SSH server below |

For trying things out, there is a small SSH server in a container. Put your public key in `.env` first:

```sh
cp .env.sample .env
make docker-up
make docker-down
```

Run `cargo fmt` and `cargo clippy` before you commit.

## Privacy

There is no account and no tracking. The app itself connects only to the servers you choose. Hosts, settings and the
command history stay on your Mac, and passwords are never saved.
