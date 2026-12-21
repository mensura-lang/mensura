# Installing the toolchain

The toolchain is one command, `mensura`.  You can run it from the published
container image, with nothing else to install, or build it from source.

Until version 1.0, any release may change the language, the command-line
interface, the serving configuration, and the deploy format without
deprecation.  The changes each release makes are listed in `CHANGELOG.md` at
the root of the repository.

No database server is needed either way.  Stores are persisted in SQLite,
which is bundled into the binary.

## The container image

Each release is published as a container image tagged with its version:

```console
$ docker pull ghcr.io/mensura-lang/mensura:0.1.0
```

The image's entry point is `mensura` itself, so the arguments after the image
name are the command's arguments:

```console
$ docker run --rm ghcr.io/mensura-lang/mensura:0.1.0 --version
mensura 0.1.0
```

To work on files in the current directory, mount it into the container and
make it the working directory.  Running as your own user lets the command
write its outputs (a database, exported tables) into that directory:

```console
$ docker run --rm -v "$PWD":/work -w /work --user "$(id -u):$(id -g)" \
    ghcr.io/mensura-lang/mensura:0.1.0 check program.mensura
```

The image holds the binary and nothing else (no shell, no package manager);
it is the same image a deployment serves a program from.  A shell alias
makes the long invocation read like a local command:

```console
$ alias mensura='docker run --rm -v "$PWD":/work -w /work --user "$(id -u):$(id -g)" ghcr.io/mensura-lang/mensura:0.1.0'
$ mensura check program.mensura
```

Only paths under the mounted directory are visible to the command, so pass
relative paths from there.

## Building from source

You need Git and a Rust toolchain, version 1.89 or later (install it with
[rustup](https://rustup.rs)).  Clone the repository at the release tag and
install the command into Cargo's bin directory:

```console
$ git clone --branch v0.1.0 https://github.com/mensura-lang/mensura
$ cd mensura
$ cargo install --locked --path crates/mensura-cli
```

Leave out `--branch v0.1.0` to build the development version on `main`
instead.  Check that the command is on your `PATH`:

```console
$ mensura --version
mensura 0.1.0
```

`mensura --help` lists the subcommands.  If you only want to try the language
without installing anything, you can run the command straight from the
workspace with `cargo run --`:

```console
$ cargo run -- check path/to/program.mensura
```

## Editor support

`mensura lsp` is a language server: it speaks the Language Server Protocol over
stdio, so an editor can show typed feedback and the same highlighting you see
in this book.  Hovering over a pipeline stage shows the table it receives and
the table it gives, and a hint at the end of each stage says what it changed.
Point your editor's generic LSP client at the `mensura lsp`
command for `.mensura` files.  The server's scope is documented in
`docs/toolkit/02-lsp.md`.

## Agent support

`mensura mcp` is a Model Context Protocol server over stdio, for coding agents.
It gives an agent this book, a page or a section at a time, and the checker as
tools: `check` reports a program's errors, `describe` what the checker knows
about each table, as `mensura describe` prints it, and `inspect` what it knows
at one position, such as an error's: the stage there, with the table it
receives and gives.  `run` runs a program over a few rows of CSV, in memory,
and `scaffold` drafts stores for CSV data, as `mensura run` and `mensura
scaffold` do.  Add the `mensura mcp` command to your agent's MCP servers.  A
tool takes a program as a file path or as its text.

With the toolchain in place, write your [first store](first-store.md).
