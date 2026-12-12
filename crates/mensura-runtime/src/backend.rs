//! The storage abstraction.
//!
//! The toolchain talks to storage only through [`StorageBackend`], so the SQL
//! dialect never leaks into the rest of the compiler and other backends can
//! be added later.  See `docs/toolkit/03-storage-backend.md`.

use std::fmt;

use mensura_types::{Lateness, ResolvedProgram, Schema, TableShape};

use crate::value::Row;

/// The principal a write carries when the toolchain itself is the writer,
/// acting in-process beside the database: a one-shot CLI command or a
/// test.  In ADR 0005's canonical form, under a trust domain that stands
/// for "this machine".  A served write carries the caller's identity
/// instead (ADR 0045 decision 8).
pub const LOCAL_PRINCIPAL: &str = "spiffe://local/service/mensura";

/// A persistent place where stores and views are materialized.
///
/// Every change to the program's inputs is a **positioned write**
/// (ADR 0045 decision 4): it takes the next position in the write log
/// under the backend's serialization point, and commits with its log
/// entry.  Positions are therefore gapless in every committed snapshot,
/// which is what lets a view be materialized "at position `N`"
/// (decision 5).
pub trait StorageBackend {
    /// Ensure the store's table exists, creating it if absent.
    fn ensure_store(&mut self, schema: &Schema) -> Result<EnsureOutcome, StorageError>;

    /// Create the program's tables on first start, or verify that the
    /// namespace was created for this program (ADR 0045 decision 9): the
    /// per-table fingerprints of the stores and registries are recorded
    /// on creation and compared afterwards, and a mismatch names the
    /// tables that differ.  Views are not fingerprinted: a changed view is
    /// rebuilt by the next materialization.
    fn guard_program(&mut self, program: &ResolvedProgram) -> Result<GuardOutcome, StorageError>;

    /// The latest committed position: the number of writes the database
    /// has taken (ADR 0045 decision 4).  Zero before the first write.
    fn position(&self) -> Result<u64, StorageError>;

    /// The position a view was last materialized at, if it ever was.
    fn view_position(&self, view: &str) -> Result<Option<u64>, StorageError>;

    /// Read a table's current rows, decoded to typed values in column order
    /// (`docs/toolkit/04-processing-layer.md`).  Rows come back ordered by
    /// the key columns (with a storage-level tiebreak within a key on an
    /// unkeyed table), so a scan is deterministic.
    fn scan(&self, table: &TableShape) -> Result<Vec<Row>, StorageError>;

    /// Ensure the view's table exists and replace its contents with `rows`
    /// in one transaction, recording `position` as the position the rows
    /// reflect (ADR 0045 decision 5): readers see the previous
    /// materialization or the new one, never a partial state.
    ///
    /// The replacement is a compare-and-set: it happens only if the view's
    /// recorded position is below `position`, so a slower materializer can
    /// never overwrite a newer result with an older one.  `definition` is
    /// the view's definition digest (`fingerprint::view_definitions`),
    /// recorded beside the position; when it differs from the recorded
    /// one, the rows were produced by another definition and are replaced
    /// whatever their position, the table recreated so that a changed
    /// shape applies.  Returns whether the replacement happened.
    fn materialize_view(
        &mut self,
        view: &TableShape,
        definition: &str,
        rows: &[Row],
        position: u64,
    ) -> Result<bool, StorageError>;

    /// Apply a batch of row changes to a table as one positioned write:
    /// every change lands or none does (`docs/toolkit/05-ingestion.md`,
    /// ADR 0034), under `principal`'s identity in the log entry.
    ///
    /// On a keyed table, a row equal to the row already stored at its key
    /// is accepted as a no-op and counted as skipped, and a row whose key
    /// is stored with different content is a conflict that rejects the
    /// batch (ADR 0045 decision 11).  The identity check runs before the
    /// lateness check, so a re-sent old row is a no-op rather than a late
    /// rejection.
    fn apply_as(
        &mut self,
        table: &TableShape,
        delta: &Delta,
        principal: &str,
    ) -> Result<Applied, StorageError>;

    /// [`StorageBackend::apply_as`] under the toolchain's own identity,
    /// [`LOCAL_PRINCIPAL`]: what a CLI command or a test writes as.
    fn apply(&mut self, table: &TableShape, delta: &Delta) -> Result<Applied, StorageError> {
        self.apply_as(table, delta, LOCAL_PRINCIPAL)
    }

    /// Advance a contract's declared closure floor (ADR 0041 decision 4)
    /// as a positioned write under `principal`: the point through which
    /// the deployment asserts the world is closed.  A floor only ever
    /// advances; lowering one is refused.  `point` is the column's own
    /// text (a normalized instant, or an integer count for an `int` point).
    fn advance_floor_as(
        &mut self,
        store: &str,
        column: &str,
        point: &str,
        principal: &str,
    ) -> Result<Floored, StorageError>;

    /// [`StorageBackend::advance_floor_as`] under [`LOCAL_PRINCIPAL`].
    fn advance_floor(
        &mut self,
        store: &str,
        column: &str,
        point: &str,
    ) -> Result<Floored, StorageError> {
        self.advance_floor_as(store, column, point, LOCAL_PRINCIPAL)
    }

    /// The effective watermark of every grain under one intake contract
    /// (ADR 0041 decision 3): `max(observed, floor)`, where the observed
    /// half is derived from the table and the floor is the declared state
    /// beside it.
    ///
    /// Read once per run, before evaluation, which is what makes a batch
    /// run deterministic and pure: two runs over the same database agree,
    /// and wall-clock time never enters the semantics (ADR 0037
    /// decision 4).
    fn watermarks(
        &self,
        table: &TableShape,
        contract: &Lateness,
    ) -> Result<Watermarks, StorageError>;
}

/// The effective watermarks of one contract, by grain (ADR 0041).
///
/// Grains are keyed by [`crate::value::Value::grain_key`], the same
/// rendering the intake uses, so the two sides cannot disagree about what
/// names a grain.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Watermarks {
    observed: std::collections::BTreeMap<Vec<String>, i64>,
    floor: Option<i64>,
}

impl Watermarks {
    pub fn new(
        observed: std::collections::BTreeMap<Vec<String>, i64>,
        floor: Option<i64>,
    ) -> Watermarks {
        Watermarks { observed, floor }
    }

    /// The effective watermark of one grain, in the point column's storage
    /// grain.  `None` where the grain has neither rows nor a floor, which
    /// is a grain nothing has ever been accepted for and no deployment has
    /// spoken about: no window of it can be called closed.
    pub fn effective(&self, grain: &[String]) -> Option<i64> {
        match (self.observed.get(grain), self.floor) {
            (Some(&observed), Some(floor)) => Some(observed.max(floor)),
            (Some(&observed), None) => Some(observed),
            (None, floor) => floor,
        }
    }
}

/// A batch of row changes against one table (ADR 0034 decision 2).
///
/// Insert and delete lists rather than DBSP's `(row, weight)` Z-set
/// encoding: weights earn their keep inside a circuit, and no circuit exists
/// until M5.  The two convert in a few lines (an insert is weight `+1`, a
/// delete `-1`), so adopting DBSP widens this representation rather than
/// replacing the interface (`docs/toolkit/04-processing-layer.md`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Delta {
    pub inserts: Vec<Row>,
    pub deletes: Vec<Row>,
}

impl Delta {
    /// The append-only delta a registry's intake produces (ADR 0033).
    pub fn appending(rows: Vec<Row>) -> Delta {
        Delta {
            inserts: rows,
            deletes: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inserts.is_empty() && self.deletes.is_empty()
    }
}

/// What [`StorageBackend::apply_as`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub inserted: usize,
    pub deleted: usize,
    /// Rows already stored identically, accepted as no-ops (ADR 0045
    /// decision 11).
    pub skipped: usize,
    /// The position this write took in the log.
    pub position: u64,
}

/// What [`StorageBackend::advance_floor_as`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Floored {
    /// The position this write took in the log.
    pub position: u64,
}

/// What [`StorageBackend::guard_program`] found (ADR 0045 decision 9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardOutcome {
    /// The namespace was empty: the program's tables were created and its
    /// fingerprint recorded.
    Created { fingerprint: String },
    /// The namespace was created for a program with the same stored
    /// tables; nothing was changed.
    Verified { fingerprint: String },
    /// The namespace was created for a different program.  Nothing was
    /// changed, and `tables` names every store or registry whose
    /// fingerprint differs, is missing from the database, or is missing
    /// from the program.
    Mismatch {
        tables: Vec<String>,
        stored: String,
        program: String,
    },
}

impl GuardOutcome {
    /// The fingerprint of the program the namespace holds, or of this
    /// program if it was just created or verified.
    pub fn fingerprint(&self) -> &str {
        match self {
            GuardOutcome::Created { fingerprint } | GuardOutcome::Verified { fingerprint } => {
                fingerprint
            }
            GuardOutcome::Mismatch { stored, .. } => stored,
        }
    }
}

/// What [`StorageBackend::ensure_store`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnsureOutcome {
    /// The table did not exist and was created.
    Created,
    /// The table already existed; nothing was changed.
    AlreadyExists,
}

/// A storage-layer failure.
#[derive(Debug)]
pub enum StorageError {
    Sqlite(rusqlite::Error),
    /// A stored value did not decode to its column's declared type.
    Decode(String),
    /// An operation refused on policy grounds rather than on a constraint
    /// or a decode failure: today, lowering a closure floor, which would
    /// retract finality already published (ADR 0041 decision 4).
    Refused(String),
    /// A write violated a declared `domain` reference (ADR 0034 decision 5).
    /// Reported against the declaration rather than as a raw SQLite
    /// constraint code, so the message names what the program said.
    ForeignKey {
        table: String,
        /// The `domain` entries the table declares, as
        /// `field -> target` pairs, since SQLite does not say which clause
        /// failed.
        references: Vec<(String, String)>,
    },
    /// A write violated the key discipline: a `singletons` tabulation holds
    /// at most one row per key (ADR 0001), and this batch repeats one
    /// within itself.  A keyless table (ADR 0067) holds at most one row.
    DuplicateKey {
        table: String,
        keyless: bool,
    },
    /// A batch carries a row whose key is already stored with different
    /// content (ADR 0045 decision 11).  A row equal to the stored one is a
    /// no-op; a different one is a conflict, since no operation updates a
    /// row (ADR 0034 decision 7).
    KeyConflict {
        table: String,
        /// The conflicting key, as `column = value` pairs.
        key: Vec<(String, String)>,
    },
    /// A batch broke the registry's `lateness` contract (ADR 0037
    /// decision 4): it contains a row whose contracted point is older than
    /// `watermark - bound`.  The batch is rejected whole, like any decode
    /// failure; the producer broke its declared delivery bound, and the
    /// violation surfaces at the boundary instead of corrupting a window
    /// already reported as final.
    Lateness {
        table: String,
        column: String,
        /// The offending row's point, rendered in the column's own form.
        point: String,
        /// The oldest still-admissible point, `watermark - bound`.
        limit: String,
        /// The watermark grain the violation happened in, as
        /// `column = value` pairs (ADR 0041 decision 2).  Empty when the
        /// contracted column is the whole key, the single-grain case.
        /// Naming it is the point of graining: it says *which* producer
        /// broke its contract, not merely that one did.
        grain: Vec<(String, String)>,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StorageError::Decode(msg) => write!(f, "decode error: {msg}"),
            StorageError::Refused(msg) => write!(f, "{msg}"),
            StorageError::ForeignKey { table, references } => {
                write!(
                    f,
                    "a row of `{table}` references a value that does not exist in "
                )?;
                match references.as_slice() {
                    [] => write!(f, "its `domain` target"),
                    [(field, target)] => write!(f, "`{target}` (the `domain` entry `{field}`)"),
                    many => {
                        let list: Vec<String> = many
                            .iter()
                            .map(|(field, target)| format!("`{target}` (via `{field}`)"))
                            .collect();
                        write!(f, "one of {}", list.join(", "))
                    }
                }
            }
            StorageError::DuplicateKey {
                table,
                keyless: true,
            } => write!(
                f,
                "`{table}` has no key, so it holds at most one row, and this \
                 batch holds more"
            ),
            StorageError::DuplicateKey { table, .. } => write!(
                f,
                "`{table}` holds at most one row per key, and this batch \
                 repeats one"
            ),
            StorageError::KeyConflict { table, key } if key.is_empty() => write!(
                f,
                "`{table}` has no key and already holds a different row; a row \
                 equal to the stored one would be a no-op, but no operation \
                 updates a row, so the batch was rejected whole"
            ),
            StorageError::KeyConflict { table, key } => {
                let pairs: Vec<String> = key
                    .iter()
                    .map(|(col, value)| format!("`{col}` = {value}"))
                    .collect();
                write!(
                    f,
                    // ADR 0045.
                    "`{table}` already holds a different row at {}; a row \
                     equal to the stored one would be a no-op, but no \
                     operation updates a row, so the batch was rejected \
                     whole",
                    pairs.join(", ")
                )
            }
            StorageError::Lateness {
                table,
                column,
                point,
                limit,
                grain,
            } => {
                write!(f, "a row of `{table}` arrived too late")?;
                if !grain.is_empty() {
                    let pairs: Vec<String> = grain
                        .iter()
                        .map(|(col, value)| format!("`{col}` = {value}"))
                        .collect();
                    write!(f, " for {}", pairs.join(", "))?;
                }
                write!(
                    f,
                    // ADR 0037.
                    ": its `{column}` is {point}, older than the oldest \
                     still-admissible point {limit} under the declared \
                     `lateness` bound, so the batch was rejected whole; \
                     the producer broke its delivery contract"
                )
            }
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StorageError::Sqlite(e) => Some(e),
            StorageError::Decode(_)
            | StorageError::Refused(_)
            | StorageError::ForeignKey { .. }
            | StorageError::DuplicateKey { .. }
            | StorageError::KeyConflict { .. }
            | StorageError::Lateness { .. } => None,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(e: rusqlite::Error) -> Self {
        StorageError::Sqlite(e)
    }
}
