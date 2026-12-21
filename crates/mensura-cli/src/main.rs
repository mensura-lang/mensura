//! The `mensura` command-line tool.
//!
//! Subcommands are added milestone by milestone (see `ROADMAP.md`):
//!
//! - `lex`   -- print the token stream of a source file (a lexer debug aid).
//! - `check` -- typecheck a program without touching a database.
//! - `run`   -- typecheck a program, create its stores in a database, and
//!   materialize its views (`docs/toolkit/04-processing-layer.md`); with
//!   `--data` or `--load`, run it over CSV files instead
//!   (`docs/toolkit/08-batch-io.md`).
//! - `scaffold` -- print store declarations for CSV files, and write the
//!   bindings they need (`docs/toolkit/08-batch-io.md`).
//! - `ingest` -- decode a batch of records and append it to a store or
//!   registry (`docs/toolkit/05-ingestion.md`).
//! - `floor` -- advance a registry's closure floor (ADR 0041).
//! - `serve` -- run a program as a service (`docs/toolkit/06-serving.md`).
//! - `deploy` -- compile a deploy configuration into a bundle
//!   (`docs/toolkit/07-deploying.md`).
//! - `token` -- generate a bearer token and its digest (ADR 0046).
//! - `health` -- probe a running instance's readiness (ADR 0046).
//! - `mcp`   -- run the MCP server over stdio (`docs/toolkit/09-mcp.md`).
//! - `lsp`   -- run the language server over stdio.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mensura_runtime::batch::{
    BatchError, Bindings, Decisions, Export, Key, OnDrop, Rows, ScaffoldFile, batch, profile,
    scaffold,
};
use mensura_runtime::{
    Delta, EnsureOutcome, SqliteBackend, StorageBackend, decode_jsonl, materialize_views,
};
use mensura_syntax::diagnostic::{self, line_col};
use mensura_syntax::{Span, in_meeting, parse_recovering, tokenize};
use mensura_types::facts;

#[derive(Parser)]
#[command(name = "mensura", about = "The Mensura toolchain", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the token stream of a source file (a lexer debug aid).
    Lex {
        /// The Mensura source file to tokenize.
        file: PathBuf,
    },
    /// Typecheck a program without creating any stores.
    Check {
        /// The Mensura source file to check.
        file: PathBuf,
        /// Print the diagnostics as JSON on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Print what the checker knows about each table: its key, columns,
    /// rows per key, and whether and how it is complete.  A program that
    /// does not check is described as far as the checker got.
    Describe {
        /// The Mensura source file to describe.
        file: PathBuf,
        /// The tables to describe; every table when none is named.
        names: Vec<String>,
        /// Add each view's stages: the table after each one.
        #[arg(long)]
        stages: bool,
        /// Print the facts, and any diagnostics, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Typecheck a program, create its stores in a database, and
    /// materialize its views.
    ///
    /// With `--data` or `--load`, the run is a function of CSV files
    /// instead: every store and registry is loaded from its file, and the
    /// views are evaluated over them, with no database involved.
    Run {
        /// The Mensura source file to run.
        file: PathBuf,
        /// The SQLite database to create the stores in.  Defaults to an
        /// ephemeral in-memory database; pass a path to persist.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Load every store `s` from `<DIR>/s.csv`, each field from the
        /// header of its name.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["load", "db"])]
        data: Option<PathBuf>,
        /// Load the stores as a bindings file says.  Its file names are
        /// relative to its own directory, or else to the working directory.
        #[arg(long, value_name = "TOML", conflicts_with = "db")]
        load: Option<PathBuf>,
        /// Load a store from this file, relative to the working directory,
        /// in place of the one `--data` or `--load` names.  Repeatable.
        #[arg(long, value_name = "STORE=FILE", conflicts_with = "db", value_parser = parse_bind)]
        bind: Vec<(String, PathBuf)>,
        /// Write `<view>.csv` for every view into this directory.
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Print a view, or a store as loaded, as a table.  Repeatable.
        #[arg(long, value_name = "NAME")]
        show: Vec<String>,
        /// How many load errors to print per store; the total is always
        /// printed.
        #[arg(long, value_name = "N", default_value_t = 20)]
        max_errors: usize,
        /// Complete the run when a view output cannot be computed (a
        /// result too large for its type): leave it out, report it, and
        /// exit with status 3.  Without it the run stops with an error.
        // ADR 0060 decision 3.
        #[arg(long)]
        keep_going: bool,
    },
    /// Show what CSV files hold; given what one file means (its key, rows
    /// per key, and completeness), print its store declaration.
    Scaffold {
        /// The CSV files: any number to profile, one to declare.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// The columns that identify the entity a row is about, all of
        /// them and only them, by field name or header, separated by
        /// commas.  A key missing a column rejects rows that are fine; a
        /// column that does not identify splits a conflict into two
        /// entities, so it is never caught.
        #[arg(
            long,
            value_name = "COLUMNS",
            value_delimiter = ',',
            conflicts_with = "by_position"
        )]
        key: Option<Vec<String>>,
        /// Key each row by its position in the file: each record is a new
        /// entity, as in a log, so a duplicated or conflicting row is
        /// never caught.
        #[arg(long)]
        by_position: bool,
        /// How many rows an entity may have: `one` or `several`.
        #[arg(long, value_name = "ONE|SEVERAL", value_parser = ["one", "several"])]
        rows: Option<String>,
        /// The file lists every entity there is: declare a registry.
        #[arg(long, conflicts_with = "partial")]
        complete: bool,
        /// The file may not list every entity: declare a store.
        #[arg(long)]
        partial: bool,
        /// The unit's name; derived from the key by default.
        #[arg(long, value_name = "NAME")]
        unit: Option<String>,
        /// Write the file's `load` entry to this bindings file, or append
        /// it when the file exists.
        #[arg(long, value_name = "TOML")]
        bindings: Option<PathBuf>,
        /// The character between cells: one ASCII character, or `\t` for
        /// a tab.  The bindings record it.
        #[arg(long, value_name = "CHAR", default_value = ",", value_parser = parse_delimiter)]
        delimiter: u8,
    },
    /// Decode a batch of records and append it to a store or registry.
    Ingest {
        /// The Mensura source file declaring the target.
        file: PathBuf,
        /// The store or registry to append to.
        target: String,
        /// A JSON Lines file of records, or `-` for standard input.
        #[arg(long)]
        data: PathBuf,
        /// The SQLite database to write to.  Defaults to an ephemeral
        /// in-memory database, which makes a dry run cheap.
        #[arg(long, default_value = ":memory:")]
        db: PathBuf,
    },
    /// Advance a registry's declared closure floor: the point through
    /// which the deployment asserts the world is closed.
    // ADR 0041.
    Floor {
        /// The Mensura source file declaring the registry.
        file: PathBuf,
        /// The registry carrying the `lateness` contract.
        target: String,
        /// The contracted point column.
        column: String,
        /// The point to advance the floor to: an RFC 3339 timestamp for an
        /// `instant` column, an integer for an `int` one.
        point: String,
        /// The SQLite database holding the floor.
        #[arg(long, default_value = ":memory:")]
        db: PathBuf,
    },
    /// Run a program as a service: intake, read, and materializer roles
    /// over a database, from a runtime configuration.
    // ADR 0045.
    Serve {
        /// The runtime configuration file (TOML).
        #[arg(long)]
        config: PathBuf,
    },
    /// Compile a deploy configuration and its program into a bundle a
    /// target's tooling brings up.
    // ADR 0046.
    Deploy {
        /// The deploy configuration file (TOML).
        config: PathBuf,
        /// The bundle directory.  Defaults to `bundle` beside the
        /// configuration file.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Generate a bearer token and print it with the SHA-256 digest a
    /// principal records.
    Token,
    /// Probe a running instance and exit zero when it reports ready.
    Health {
        /// The instance's address, as `host:port`.
        address: String,
        /// How long to wait on each of connecting, writing, and reading,
        /// in seconds.
        #[arg(long, default_value_t = 5)]
        timeout: u64,
    },
    /// Run the MCP server over stdio: the book, the checker, and the facts
    /// it knows about a program, for agents.
    Mcp,
    /// Run the language server, speaking LSP over stdio.
    Lsp,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Lex { file } => cmd_lex(&file),
        Command::Check { file, json } => cmd_check(&file, json),
        Command::Describe {
            file,
            names,
            stages,
            json,
        } => cmd_describe(&file, &names, stages, json),
        Command::Run {
            file,
            db,
            data,
            load,
            bind,
            out,
            show,
            max_errors,
            keep_going,
        } => {
            let on_drop = if keep_going {
                OnDrop::KeepGoing
            } else {
                OnDrop::Stop
            };
            let files = match (data, load) {
                (Some(dir), _) => Some(BatchFiles::Data(dir)),
                (None, Some(toml)) => Some(BatchFiles::Load(toml)),
                // `--bind` alone reads every other store from the working
                // directory under the default bindings.
                (None, None) if !bind.is_empty() => Some(BatchFiles::Data(PathBuf::new())),
                (None, None) => None,
            };
            match files {
                Some(files) => cmd_batch(
                    &file,
                    &files,
                    &bind,
                    out.as_deref(),
                    &show,
                    max_errors,
                    on_drop,
                ),
                None if out.is_some() || !show.is_empty() => {
                    eprintln!("error: `--out` and `--show` need `--data`, `--load`, or `--bind`");
                    ExitCode::FAILURE
                }
                None => cmd_run(
                    &file,
                    &db.unwrap_or_else(|| PathBuf::from(":memory:")),
                    on_drop,
                ),
            }
        }
        Command::Scaffold {
            files,
            key,
            by_position,
            rows,
            complete,
            partial,
            unit,
            bindings,
            delimiter,
        } => {
            let key = match (key, by_position) {
                (Some(columns), _) => Some(Key::Columns(columns)),
                (None, true) => Some(Key::Position),
                (None, false) => None,
            };
            let rows = rows.map(|r| if r == "one" { Rows::One } else { Rows::Several });
            let complete = match (complete, partial) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            cmd_scaffold(
                &files,
                key,
                rows,
                complete,
                unit,
                bindings.as_deref(),
                delimiter,
            )
        }
        Command::Ingest {
            file,
            target,
            data,
            db,
        } => cmd_ingest(&file, &target, &data, &db),
        Command::Floor {
            file,
            target,
            column,
            point,
            db,
        } => cmd_floor(&file, &target, &column, &point, &db),
        Command::Serve { config } => cmd_serve(&config),
        Command::Deploy { config, out } => cmd_deploy(&config, out.as_deref()),
        Command::Token => cmd_token(),
        Command::Health { address, timeout } => cmd_health(&address, timeout),
        Command::Mcp => cmd_mcp(),
        Command::Lsp => cmd_lsp(),
    }
}

/// Run a program as a service until `SIGTERM` or `SIGINT`
/// (`docs/toolkit/06-serving.md`).  Startup refuses, with a diagnostic, a
/// configuration that does not load, a program that does not typecheck, a
/// database this build cannot serve, or a namespace created for a
/// different program.
fn cmd_serve(config: &Path) -> ExitCode {
    match mensura_serve::run(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(mensura_serve::StartError::Program(diagnostics)) => {
            for d in diagnostics {
                eprintln!("{d}");
            }
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Compile a deploy configuration into a bundle
/// (`docs/toolkit/07-deploying.md`).  Nothing is written unless the
/// program typechecks and every generated file validates.
fn cmd_deploy(config: &Path, out: Option<&Path>) -> ExitCode {
    let bundle = match mensura_deploy::compile(config) {
        Ok(bundle) => bundle,
        Err(mensura_deploy::DeployError::Program(diagnostics)) => {
            for d in diagnostics {
                eprintln!("{d}");
            }
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let out = out.map_or_else(|| mensura_deploy::default_out(config), Path::to_path_buf);
    if let Err(e) = bundle.write(&out) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    for file in &bundle.files {
        println!("wrote {}", out.join(&file.path).display());
    }
    for note in &bundle.notes {
        eprintln!("note: {note}");
    }
    ExitCode::SUCCESS
}

/// Print a fresh bearer token and its digest.  The token goes to the
/// client; only the digest goes into a configuration.
fn cmd_token() -> ExitCode {
    match mensura_serve::auth::new_token() {
        Ok(token) => {
            println!("token        = {token}");
            println!("token_sha256 = \"{}\"", mensura_serve::auth::digest(&token));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: cannot read the operating system's randomness: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Probe an instance's readiness: the container's health check.
fn cmd_health(address: &str, timeout: u64) -> ExitCode {
    match mensura_serve::probe::health(address, std::time::Duration::from_secs(timeout)) {
        Ok(ready) => {
            println!(
                "ready: namespace {}, position {}",
                ready.namespace, ready.position
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_mcp() -> ExitCode {
    match mensura_mcp::run_stdio() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: MCP server: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_lsp() -> ExitCode {
    match mensura_lsp::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: language server: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_lex(path: &Path) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    match tokenize(&src) {
        Ok(tokens) => {
            for tok in &tokens {
                let (line, col) = line_col(&src, tok.span.start);
                println!("{line}:{col}\t{:?}", tok.kind);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            report(path, &src, &err.message, err.span);
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(path: &Path, json: bool) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    if json {
        let analysis = facts::analyze(&src);
        let out = serde_json::json!({
            "version": facts::VERSION,
            "ok": analysis.ok(),
            "diagnostics": facts::diagnostics_json(&src, &analysis.diagnostics),
        });
        println!("{out:#}");
        return exit_ok(analysis.ok());
    }
    // A well-typed program prints nothing: the exit code is the answer.
    match frontend(path, &src) {
        Ok(_) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}

fn exit_ok(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Print the facts of a program's tables (`docs/toolkit/09-mcp.md`), as
/// far as the checker got.  Diagnostics go to stderr, or into the JSON.
fn cmd_describe(path: &Path, names: &[String], stages: bool, json: bool) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    let analysis = facts::analyze(&src);
    let mut tables = Vec::new();
    for name in names {
        match analysis.table(name) {
            Some(t) => tables.push(t),
            None => {
                eprintln!("error: no table `{name}` in {}", path.display());
                return ExitCode::FAILURE;
            }
        }
    }
    if names.is_empty() {
        tables = analysis.tables.iter().collect();
    }
    if json {
        let out = serde_json::json!({
            "version": facts::VERSION,
            "ok": analysis.ok(),
            "diagnostics": facts::diagnostics_json(&src, &analysis.diagnostics),
            "tables": facts::tables_json(&src, &tables, stages),
        });
        println!("{out:#}");
    } else {
        for d in &analysis.diagnostics {
            report(path, &src, &d.message, d.span);
            for note in &d.notes {
                eprintln!(
                    "{}",
                    diagnostic::render_note(path, &src, &note.message, note.span)
                );
            }
        }
        print!("{}", facts::render_text(&src, &tables, stages));
    }
    exit_ok(analysis.ok())
}

fn cmd_run(path: &Path, db_path: &Path, on_drop: OnDrop) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    let Ok(program) = frontend(path, &src) else {
        return ExitCode::FAILURE;
    };

    let Some(mut backend) = open_db(db_path) else {
        return ExitCode::FAILURE;
    };
    if db_path.as_os_str() == ":memory:" {
        eprintln!("note: using an in-memory database; pass --db <path> to persist");
    }
    for schema in &program.schemas {
        let noun = schema.kind.keyword();
        match backend.ensure_store(schema) {
            Ok(EnsureOutcome::Created) => {
                println!(
                    "created {noun} {} ({} columns)",
                    schema.store,
                    schema.columns.len()
                );
            }
            Ok(EnsureOutcome::AlreadyExists) => {
                println!("{noun} {} already exists", schema.store);
            }
            Err(e) => {
                eprintln!("error: {noun} {}: {e}", schema.store);
                return ExitCode::FAILURE;
            }
        }
    }
    match materialize_views(&mut backend, &program) {
        Ok(materialized) if on_drop == OnDrop::Stop && !materialized.dropped.is_empty() => {
            for drop in &materialized.dropped {
                eprintln!("error: {drop}");
            }
            ExitCode::FAILURE
        }
        Ok(materialized) => {
            for (name, rows) in materialized.views {
                let noun = if rows == 1 { "row" } else { "rows" };
                println!("materialized view {name} ({rows} {noun})");
            }
            println!("views reflect position {}", materialized.position);
            report_dropped(&materialized.dropped)
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Where a batch run's files come from (ADR 0058 decision 7).
enum BatchFiles {
    /// A directory, under the default bindings.
    Data(PathBuf),
    /// A bindings file, whose file names are relative to its directory.
    Load(PathBuf),
}

/// The hint after a data file that cannot be read.  Under `--data` each
/// store reads `<store>.csv`, so a file named otherwise needs a bindings
/// file (`docs/toolkit/08-batch-io.md`).  A bindings file names its files
/// relative to its own directory; `nearby` is the file's name relative to
/// that directory when one level down holds a file of the same name.
fn unreadable_file_hint(source: &BatchFiles, nearby: Option<&str>) -> String {
    match source {
        BatchFiles::Data(_) => "; `--data` reads each store from `<store>.csv`, and to read a \
                                file with another name, bind it to the store in a bindings file \
                                (`[[load]]` with `store` and `file`) and run with \
                                `--load <bindings.toml>`"
            .to_string(),
        BatchFiles::Load(toml) => {
            let dir = match toml.parent() {
                Some(dir) if !dir.as_os_str().is_empty() => dir.display().to_string(),
                _ => ".".to_string(),
            };
            let mut hint = format!(
                "; a bindings file names each file relative to the directory that \
                 holds it (`{dir}`)"
            );
            if let Some(path) = nearby {
                hint.push_str(&format!(", and there the file is `{path}`"));
            }
            hint
        }
    }
}

/// The file a binding names.  Under `--data` it is in the directory.  A
/// bindings file names it relative to its own directory or, when no such
/// file is there, to the working directory; a file in both that is not
/// the same file is an error, since either might be meant.
/// `cwd` is the working directory, empty for the process's own.
fn data_file(source: &BatchFiles, dir: &Path, name: &str, cwd: &Path) -> Result<PathBuf, String> {
    let beside = dir.join(name);
    let BatchFiles::Load(toml) = source else {
        return Ok(beside);
    };
    let here = cwd.join(name);
    match (beside.is_file(), here.is_file()) {
        (true, true) if !same_file(&beside, &here) => Err(format!(
            "`{name}` names two files: `{}` beside {} and `{}` in the working \
             directory; give it a path that names one, or bind it with \
             `--bind <store>={name}`",
            beside.display(),
            toml.display(),
            here.display()
        )),
        (false, true) => Ok(here),
        _ => Ok(beside),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// A `--bind` argument, `store=file`.
fn parse_bind(arg: &str) -> Result<(String, PathBuf), String> {
    match arg.split_once('=') {
        Some((store, file)) if !store.is_empty() && !file.is_empty() => {
            Ok((store.to_string(), PathBuf::from(file)))
        }
        _ => Err(format!("`{arg}` is not `<store>=<file>`")),
    }
}

/// A `--delimiter` argument: one ASCII character, or `\t` for a tab, which
/// a shell makes awkward to type.
fn parse_delimiter(arg: &str) -> Result<u8, String> {
    match arg.as_bytes() {
        b"\\t" => Ok(b'\t'),
        [byte] if byte.is_ascii() => Ok(*byte),
        _ => Err(format!("`{arg}` is not one ASCII character or `\\t`")),
    }
}

/// `mensura scaffold`: without the decisions, the profile of each file;
/// with them, one file's declaration (`docs/toolkit/08-batch-io.md`,
/// "Scaffolding a program").
fn cmd_scaffold(
    paths: &[PathBuf],
    key: Option<Key>,
    rows: Option<Rows>,
    complete: Option<bool>,
    unit: Option<String>,
    bindings_path: Option<&Path>,
    delimiter: u8,
) -> ExitCode {
    let decided = key.is_some() || rows.is_some() || complete.is_some() || unit.is_some();
    if !decided && bindings_path.is_some() {
        eprintln!(
            "error: `--bindings` needs the decisions: `--key`, `--rows`, and `--complete` or `--partial`"
        );
        return ExitCode::FAILURE;
    }
    let decisions = match (key, rows, complete) {
        _ if !decided => None,
        (Some(key), Some(rows), Some(complete)) => Some(Decisions {
            key,
            rows,
            complete,
            unit,
        }),
        (key, rows, complete) => {
            let mut missing = Vec::new();
            if key.is_none() {
                missing.push("`--key <columns>` or `--by-position`");
            }
            if rows.is_none() {
                missing.push("`--rows one|several`");
            }
            if complete.is_none() {
                missing.push("`--complete` or `--partial`");
            }
            eprintln!("error: the declaration also needs {}", missing.join(", "));
            return ExitCode::FAILURE;
        }
    };
    if decisions.is_some() && paths.len() != 1 {
        eprintln!(
            "error: declare one file at a time; with `--bindings`, each call adds its \
             file's entry to the same bindings file"
        );
        return ExitCode::FAILURE;
    }
    // Each file is named in the bindings relative to the bindings file's
    // directory when it lies under it, and as given otherwise, which the
    // working-directory fallback reads.
    let dir = bindings_path
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty());
    let mut contents = Vec::new();
    for path in paths {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("error: cannot read {}: {e}", path.display());
                return ExitCode::FAILURE;
            }
        };
        let name = dir
            .and_then(|d| {
                let d = d.canonicalize().ok()?;
                let p = path.canonicalize().ok()?;
                Some(p.strip_prefix(d).ok()?.display().to_string())
            })
            .unwrap_or_else(|| path.display().to_string());
        contents.push((name, bytes));
    }
    let files: Vec<ScaffoldFile<'_>> = contents
        .iter()
        .map(|(file, bytes)| ScaffoldFile { file, bytes })
        .collect();
    let options = mensura_runtime::batch::Options {
        delimiter,
        ..Default::default()
    };
    let Some(decisions) = decisions else {
        match profile(&files, &options) {
            Ok(profiles) => {
                for p in &profiles {
                    println!("{}", p.render());
                }
                println!(
                    "A file cannot say what it means.  Declare one file by saying:\n  \
                     --key <columns> | --by-position   what identifies the entity a row is about\n  \
                     --rows one | several              how many rows an entity may have\n  \
                     --complete | --partial            whether the file lists every entity there is\n\
                     The key is the columns that identify what a row is about, all and only those.\n  \
                     by position     every row is a new entity: a duplicated or conflicting row\n  \
                     \x20               is never caught\n  \
                     a column short  rows that are fine are rejected\n  \
                     a column extra  a column that does not identify splits a conflict into two\n  \
                     \x20               entities, so it is never caught"
                );
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
    };
    let file = files.into_iter().next().expect("one file");
    let scaffold = match scaffold(&[(file, decisions)], &options) {
        Ok(scaffold) => scaffold,
        Err(e) => {
            for line in e.lines() {
                eprintln!("error: {line}");
            }
            return ExitCode::FAILURE;
        }
    };
    print!("{}", scaffold.source);
    match bindings_path {
        Some(path) => {
            // An existing bindings file gets the entry appended, unless it
            // already loads the store.
            let mut text = String::new();
            if path.exists() {
                let Some(existing) = read_source(path) else {
                    return ExitCode::FAILURE;
                };
                let ours = Bindings::from_toml(&scaffold.bindings)
                    .expect("scaffold writes valid bindings");
                match Bindings::from_toml(&existing) {
                    Ok(theirs) => {
                        let store = &ours.loads[0].store;
                        if theirs.loads.iter().any(|l| &l.store == store) {
                            eprintln!(
                                "error: {} already loads `{store}`; scaffold does not overwrite an entry",
                                path.display()
                            );
                            return ExitCode::FAILURE;
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {}: {e}", path.display());
                        return ExitCode::FAILURE;
                    }
                }
                text = existing.trim_end().to_string() + "\n\n";
            }
            text.push_str(&scaffold.bindings);
            if let Err(e) = std::fs::write(path, &text) {
                eprintln!("error: cannot write {}: {e}", path.display());
                return ExitCode::FAILURE;
            }
            eprintln!(
                "note: wrote {}; save the declarations and run them with \
                 `mensura run <file> --load {}`",
                path.display(),
                path.display()
            );
        }
        None if scaffold.needs_bindings => eprintln!(
            "note: the declaration needs bindings to load; pass `--bindings <toml>` to write them"
        ),
        None => {}
    }
    ExitCode::SUCCESS
}

/// The name, relative to `dir`, of a file called `name` one directory
/// below `dir`, if there is exactly one.
fn nearby_file(dir: &Path, name: &str) -> Option<String> {
    let file_name = Path::new(name).file_name()?;
    let found: Vec<PathBuf> = std::fs::read_dir(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    })
    .ok()?
    .filter_map(Result::ok)
    .map(|entry| entry.path().join(file_name))
    .filter(|path| path.is_file())
    .collect();
    match found.as_slice() {
        [path] => {
            let sub = path.parent()?.file_name()?;
            Some(Path::new(sub).join(file_name).display().to_string())
        }
        _ => None,
    }
}
/// Run a program as a function of CSV files (`docs/toolkit/08-batch-io.md`,
/// ADR 0058): the shell around `mensura_runtime::batch`, which reads the
/// files it names and writes what it returns.
fn cmd_batch(
    path: &Path,
    source: &BatchFiles,
    bind: &[(String, PathBuf)],
    out: Option<&Path>,
    show: &[String],
    max_errors: usize,
    on_drop: OnDrop,
) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    let Ok(program) = frontend(path, &src) else {
        return ExitCode::FAILURE;
    };

    let is_table = |name: &String| {
        program.schemas.iter().any(|s| &s.store == name)
            || program.views.iter().any(|v| &v.name == name)
    };
    if let Some(name) = show.iter().find(|name| !is_table(name)) {
        eprintln!("error: `--show {name}`: the program declares no such store or view");
        return ExitCode::FAILURE;
    }

    let (mut bindings, dir) = match source {
        BatchFiles::Data(dir) => (Bindings::default_for(&program), dir.clone()),
        BatchFiles::Load(toml) => {
            let Some(text) = read_source(toml) else {
                return ExitCode::FAILURE;
            };
            match Bindings::from_toml(&text) {
                Ok(bindings) => {
                    let dir = toml.parent().map(Path::to_path_buf).unwrap_or_default();
                    (bindings, dir)
                }
                Err(e) => {
                    eprintln!("error: {}: {e}", toml.display());
                    return ExitCode::FAILURE;
                }
            }
        }
    };
    // A `--bind` names a store's file from the working directory, in place
    // of the one the bindings name, or as a new entry under `--load`.
    let mut bound = std::collections::BTreeSet::new();
    for (store, file) in bind {
        if !program.schemas.iter().any(|s| &s.store == store) {
            eprintln!(
                "error: `--bind {store}=...`: the program declares no such store or registry"
            );
            return ExitCode::FAILURE;
        }
        let name = file.display().to_string();
        match bindings.loads.iter_mut().find(|l| &l.store == store) {
            Some(load) => load.file = name.clone(),
            None => bindings.loads.push(mensura_runtime::batch::Load {
                store: store.clone(),
                file: name.clone(),
                options: Default::default(),
                collapse: false,
                columns: BTreeMap::new(),
            }),
        }
        bound.insert(name);
    }
    let mut files = BTreeMap::new();
    for name in bindings.files() {
        let file = if bound.contains(name) {
            PathBuf::from(name)
        } else {
            match data_file(source, &dir, name, Path::new("")) {
                Ok(file) => file,
                Err(message) => {
                    eprintln!("error: {message}");
                    return ExitCode::FAILURE;
                }
            }
        };
        match std::fs::read(&file) {
            Ok(bytes) => {
                files.insert(name.to_string(), bytes);
            }
            Err(e) => {
                let nearby = match source {
                    BatchFiles::Load(_) => nearby_file(&dir, name),
                    BatchFiles::Data(_) => None,
                };
                eprintln!(
                    "error: cannot read {}: {e}{}",
                    file.display(),
                    unreadable_file_hint(source, nearby.as_deref())
                );
                return ExitCode::FAILURE;
            }
        }
    }

    let outputs = match batch(&program, &bindings, &files, on_drop) {
        Ok(outputs) => outputs,
        Err(errors) => {
            report_batch_errors(&errors, max_errors);
            return ExitCode::FAILURE;
        }
    };

    for schema in &program.schemas {
        let rows = outputs.stores[&schema.store].rows.len();
        let noun = if rows == 1 { "row" } else { "rows" };
        println!(
            "loaded {} {} ({rows} {noun})",
            schema.kind.keyword(),
            schema.store
        );
    }
    for view in &program.views {
        let rows = outputs.views[&view.name].rows.len();
        let noun = if rows == 1 { "row" } else { "rows" };
        println!("evaluated view {} ({rows} {noun})", view.name);
    }
    if let Some(out) = out {
        if let Err(e) = std::fs::create_dir_all(out) {
            eprintln!("error: cannot create {}: {e}", out.display());
            return ExitCode::FAILURE;
        }
        for (name, export) in &outputs.views {
            let file = out.join(format!("{name}.csv"));
            if let Err(e) = std::fs::write(&file, export.csv()) {
                eprintln!("error: cannot write {}: {e}", file.display());
                return ExitCode::FAILURE;
            }
        }
    }
    for name in show {
        let export = outputs.stores.get(name).or_else(|| outputs.views.get(name));
        if let Some(export) = export {
            println!();
            print_table(name, export);
        }
    }
    report_dropped(&outputs.dropped)
}

/// Report the view outputs a `--keep-going` run left out, and exit with
/// status 3 if there were any (ADR 0060 decision 3).
fn report_dropped(dropped: &[mensura_runtime::DroppedOutput]) -> ExitCode {
    if dropped.is_empty() {
        return ExitCode::SUCCESS;
    }
    for drop in dropped {
        eprintln!("warning: {drop}");
    }
    let noun = if dropped.len() == 1 {
        "output"
    } else {
        "outputs"
    };
    eprintln!("{} view {noun} dropped", dropped.len());
    ExitCode::from(3)
}

/// Print at most `max` errors per store, in the order found, then how many
/// there were.
fn report_batch_errors(errors: &[BatchError], max: usize) {
    let mut printed: BTreeMap<Option<&str>, usize> = BTreeMap::new();
    for error in errors {
        let count = printed.entry(error.store.as_deref()).or_default();
        *count += 1;
        // Only what is about one store's data is capped.
        if *count <= max || error.store.is_none() {
            eprintln!("error: {error}");
        }
    }
    for (store, count) in &printed {
        if let Some(store) = store.filter(|_| *count > max) {
            eprintln!(
                "note: `{store}` has {count} errors; {} are not shown (see `--max-errors`)",
                count - max
            );
        }
    }
    let noun = if errors.len() == 1 { "error" } else { "errors" };
    eprintln!("{} {noun}; no output was written", errors.len());
}

/// Print a table for a person to read: the export's own cell texts, in
/// aligned columns.  Not a stable format.
fn print_table(name: &str, export: &Export) {
    let width = |s: &String| s.chars().count();
    let widths: Vec<usize> = (0..export.headers.len())
        .map(|i| {
            let cells = export.rows.iter().map(|row| width(&row[i]));
            cells.chain([width(&export.headers[i])]).max().unwrap_or(0)
        })
        .collect();
    let line = |cells: &[String]| {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect();
        println!("{}", padded.join("  ").trim_end());
    };
    let rows = export.rows.len();
    let noun = if rows == 1 { "row" } else { "rows" };
    println!("{name} ({rows} {noun})");
    line(&export.headers);
    let rules: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
    line(&rules);
    export.rows.iter().for_each(|row| line(row));
}

/// Advance a registry's declared closure floor (ADR 0041 decision 4).
///
/// The floor is the half of the watermark that no data derives: it is the
/// deployment asserting that the world is closed through a point, which is
/// what lets the windows of a machine that has gone quiet close at all.
/// It lives in the database rather than in the program, so advancing time
/// is an operation rather than a recompile, and `mensura run` stays a
/// function of the database.
fn cmd_floor(path: &Path, target: &str, column: &str, point: &str, db_path: &Path) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    let Ok(program) = frontend(path, &src) else {
        return ExitCode::FAILURE;
    };
    let Some(schema) = program.schemas.iter().find(|s| s.store == target) else {
        eprintln!(
            "error: no store or registry named `{target}` in {}",
            path.display()
        );
        return ExitCode::FAILURE;
    };
    let Some(contract) = schema.lateness.iter().find(|l| l.column == column) else {
        let declared: Vec<&str> = schema.lateness.iter().map(|l| l.column.as_str()).collect();
        eprintln!(
            "error: `{target}` declares no `lateness` on `{column}`{}; a floor \
             is the closure half of a contract, so there is nothing for it to \
             raise",
            if declared.is_empty() {
                String::new()
            } else {
                format!(" (it contracts {})", declared.join(", "))
            }
        );
        return ExitCode::FAILURE;
    };
    // Read the point by the scalar grammar of its column's type and store
    // it normalized, exactly as the decoder does for an ingested row
    // (ADR 0036 decision 7, ADR 0057 decision 4).
    let stored = match schema.columns.iter().find(|c| c.name == contract.column) {
        Some(column) => match mensura_runtime::scalar::parse_scalar(&column.ty, point) {
            Ok(mensura_runtime::Value::Instant(text)) => text,
            Ok(mensura_runtime::Value::Int(n)) => n.to_string(),
            // A contract is on an `instant` or an `int` column; the
            // backend rejects anything else.
            Ok(_) => point.to_string(),
            Err(message) => {
                eprintln!("error: {message}");
                return ExitCode::FAILURE;
            }
        },
        None => point.to_string(),
    };

    let Some(mut backend) = open_db(db_path) else {
        return ExitCode::FAILURE;
    };
    if db_path.as_os_str() == ":memory:" {
        eprintln!("note: using an in-memory database; pass --db <path> to persist");
    }
    match backend.advance_floor(target, column, &stored) {
        Ok(floored) => {
            println!(
                "{target}.{column} is closed through {stored} (position {})",
                floored.position
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Decode a batch of records and append it to a store or registry
/// (`docs/toolkit/05-ingestion.md`, ADR 0034).
fn cmd_ingest(path: &Path, target: &str, data: &Path, db_path: &Path) -> ExitCode {
    let Some(src) = read_source(path) else {
        return ExitCode::FAILURE;
    };
    // Typecheck first, so ingestion never writes against an unresolved
    // schema.
    let Ok(program) = frontend(path, &src) else {
        return ExitCode::FAILURE;
    };

    let Some(schema) = program.schemas.iter().find(|s| s.store == target) else {
        if program.views.iter().any(|v| v.name == target) {
            eprintln!(
                "error: `{target}` is a view; a view is computed from its \
                 sources, not written to"
            );
        } else {
            let mut known: Vec<&str> = program.schemas.iter().map(|s| s.store.as_str()).collect();
            known.sort_unstable();
            eprintln!(
                "error: no store or registry named `{target}` in {}{}",
                path.display(),
                if known.is_empty() {
                    String::new()
                } else {
                    format!("; it declares {}", known.join(", "))
                }
            );
        }
        return ExitCode::FAILURE;
    };

    let payload = if data.as_os_str() == "-" {
        match std::io::read_to_string(std::io::stdin()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read standard input: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match std::fs::read_to_string(data) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {}: {e}", data.display());
                return ExitCode::FAILURE;
            }
        }
    };

    let rows = match decode_jsonl(schema, &payload) {
        Ok(rows) => rows,
        Err(e) => {
            let where_ = if data.as_os_str() == "-" {
                "<stdin>".to_string()
            } else {
                data.display().to_string()
            };
            eprintln!("error: {where_}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let Some(mut backend) = open_db(db_path) else {
        return ExitCode::FAILURE;
    };
    if db_path.as_os_str() == ":memory:" {
        eprintln!("note: using an in-memory database; pass --db <path> to persist");
    }
    // Every `domain` target must exist before its referent, and foreign keys
    // are enforced (ADR 0034 decision 5), so ensure the whole program's
    // tables rather than just this one.
    for s in &program.schemas {
        if let Err(e) = backend.ensure_store(s) {
            eprintln!("error: {} {}: {e}", s.kind.keyword(), s.store);
            return ExitCode::FAILURE;
        }
    }

    // One transaction: every record lands or none does.
    match backend.apply(&schema.shape(), &Delta::appending(rows)) {
        Ok(applied) => {
            let noun = if applied.inserted == 1 { "row" } else { "rows" };
            let skipped = if applied.skipped > 0 {
                format!(", {} already stored", applied.skipped)
            } else {
                String::new()
            };
            println!(
                "appended {} {noun} to {} {target}{skipped} (position {})",
                applied.inserted,
                schema.kind.keyword(),
                applied.position
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Open the backing database, reporting a failure to stderr.
fn open_db(db_path: &Path) -> Option<SqliteBackend> {
    let opened = if db_path.as_os_str() == ":memory:" {
        SqliteBackend::open_in_memory()
    } else {
        SqliteBackend::open(db_path)
    };
    match opened {
        Ok(backend) => Some(backend),
        Err(e) => {
            eprintln!("error: cannot open database {}: {e}", db_path.display());
            None
        }
    }
}

/// The shared compiler frontend: lex, parse, and resolve `src`, reporting every
/// diagnostic to stderr.  Returns the resolved program on success, or `Err(())`
/// once diagnostics have been printed.  `check`, `run`, and `ingest` all build
/// on it.
fn frontend(path: &Path, src: &str) -> Result<mensura_types::ResolvedProgram, ()> {
    let tokens = match tokenize(src) {
        Ok(tokens) => tokens,
        Err(err) => {
            report(path, src, &err.message, err.span);
            return Err(());
        }
    };
    // An operator meeting does not stop the parse: it is reported, with
    // the diagnostics checking finds elsewhere, and the program is still
    // refused (docs/toolkit/10-diagnostics.md).
    let (program, parse_errors) = match parse_recovering(&tokens) {
        Ok(recovered) => (recovered.parsed.program, recovered.errors),
        Err(errors) => {
            for err in &errors {
                report(path, src, &err.message_in(src), err.span);
            }
            return Err(());
        }
    };
    for err in &parse_errors {
        report(path, src, &err.message_in(src), err.span);
    }
    let resolved = mensura_types::resolve(&program).map_err(|errors| {
        for err in errors.iter().filter(|e| !in_meeting(&parse_errors, e.span)) {
            report(path, src, &err.message, err.span);
            for note in &err.notes {
                eprintln!(
                    "{}",
                    diagnostic::render_note(path, src, &note.message, note.span)
                );
            }
        }
    })?;
    if parse_errors.is_empty() {
        Ok(resolved)
    } else {
        Err(())
    }
}

fn read_source(path: &Path) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(src) => Some(src),
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            None
        }
    }
}

/// Print a span-located diagnostic: the message, its `file:line:col`
/// location, and the source line with the span underlined.
fn report(path: &Path, src: &str, message: &str, span: Span) {
    eprintln!("{}", diagnostic::render(path, src, message, span));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_data_file_points_at_the_bindings_file() {
        let load = || BatchFiles::Load(PathBuf::from("load.toml"));
        for (source, nearby, needle) in [
            (BatchFiles::Data(PathBuf::from("data")), None, "`--load"),
            (
                BatchFiles::Data(PathBuf::from("data")),
                None,
                "`<store>.csv`",
            ),
            // A bindings file's names are relative to its directory.
            (load(), None, "relative to the directory"),
            (load(), None, "(`.`)"),
            (load(), Some("data/a.csv"), "`data/a.csv`"),
            (
                BatchFiles::Load(PathBuf::from("job/load.toml")),
                None,
                "(`job`)",
            ),
        ] {
            assert!(
                unreadable_file_hint(&source, nearby).contains(needle),
                "{needle}"
            );
        }
    }

    #[test]
    fn a_file_one_directory_down_is_found() {
        let root = std::env::temp_dir().join(format!("mensura-nearby-{}", std::process::id()));
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/a.csv"), "x\n").unwrap();
        assert_eq!(nearby_file(&root, "a.csv").as_deref(), Some("data/a.csv"));
        assert_eq!(nearby_file(&root, "b.csv"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_bindings_file_names_a_file_beside_it_or_in_the_working_directory() {
        let root = std::env::temp_dir().join(format!("mensura-paths-{}", std::process::id()));
        let (job, cwd) = (root.join("job"), root.join("cwd"));
        for dir in [&job, &cwd] {
            std::fs::create_dir_all(dir.join("data")).unwrap();
        }
        std::fs::write(job.join("data/beside.csv"), "x\n").unwrap();
        std::fs::write(cwd.join("data/here.csv"), "x\n").unwrap();
        std::fs::write(job.join("data/both.csv"), "x\n").unwrap();
        std::fs::write(cwd.join("data/both.csv"), "x\n").unwrap();
        let load = BatchFiles::Load(job.join("load.toml"));
        let file = |name: &str| data_file(&load, &job, name, &cwd);
        assert_eq!(file("data/beside.csv"), Ok(job.join("data/beside.csv")));
        assert_eq!(file("data/here.csv"), Ok(cwd.join("data/here.csv")));
        // Neither: the file beside the bindings, which the error then names.
        assert_eq!(file("data/none.csv"), Ok(job.join("data/none.csv")));
        let both = file("data/both.csv").expect_err("two files");
        assert!(both.contains("names two files"), "{both}");
        // Under `--data`, only the directory.
        let data = BatchFiles::Data(job.clone());
        assert_eq!(
            data_file(&data, &job, "data/here.csv", &cwd),
            Ok(job.join("data/here.csv"))
        );
        // The same file reached both ways is not two files.
        let same = BatchFiles::Load(cwd.join("load.toml"));
        assert_eq!(
            data_file(&same, &cwd, "data/here.csv", &cwd),
            Ok(cwd.join("data/here.csv"))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_bind_names_a_store_and_a_file() {
        assert_eq!(
            parse_bind("passengers=data/train.csv"),
            Ok(("passengers".into(), PathBuf::from("data/train.csv")))
        );
        for bad in ["passengers", "=a.csv", "passengers="] {
            assert!(parse_bind(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_delimiter_is_one_ascii_character_or_a_tab() {
        assert_eq!(parse_delimiter(";"), Ok(b';'));
        assert_eq!(parse_delimiter("\\t"), Ok(b'\t'));
        assert_eq!(parse_delimiter("\t"), Ok(b'\t'));
        for bad in ["", ";;", "§"] {
            assert!(parse_delimiter(bad).is_err(), "{bad}");
        }
    }
}
