//! The stage trace: the table type after each stage of a view's pipelines,
//! kept whether the view checks or not (`docs/toolkit/09-mcp.md`, "Partway
//! types").
//!
//! The checker records a stage as it types it.  A stage that fails only
//! for want of a fact its input lacks (completeness, or tie-freedom) still
//! has a determined output: the checker types it again with the fact
//! granted, reports the error, and carries on with that output, so the
//! stages after it keep their types and their own errors.  A stage whose
//! output is unknown ends its pipeline, and the stages after it are
//! recorded as not checked.

use mensura_syntax::Span;

use crate::expr_check::{Note, TypeError};
use crate::table::{Arranged, Completeness, TableType};

use super::PipeTy;

/// The stages of one view body, in the order the checker reached them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trace {
    pub stages: Vec<Stage>,
    /// The stages the body's result came from.
    pub result: Vec<usize>,
}

/// One stage: a source read or an operation applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Stage {
    pub kind: StageKind,
    /// The source name, or the operation with its arguments.
    pub span: Span,
    /// The stages whose outputs are this stage's input: none for a source,
    /// one for an operation, two for one over a written pair.
    pub inputs: Vec<usize>,
    /// The output type, unless the stage failed or was not checked.
    pub output: Option<PipeTy>,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StageKind {
    /// A store, registry, view, or partition part, read by name.
    Source(String),
    /// A pipeline operation, by name.
    Op(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Checked,
    /// The stage needs facts its input lacks; its output is the one it
    /// would have with them.
    Unmet(Vec<Fact>),
    /// The stage failed and its output is unknown.
    Failed,
    /// An earlier stage failed, so this one was not checked.
    NotChecked,
}

/// A fact a stage may require of its input and that the checker can grant
/// to find the output the stage would have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    Complete,
    Arranged,
}

impl Fact {
    pub const ALL: [Fact; 2] = [Fact::Complete, Fact::Arranged];

    pub fn name(self) -> &'static str {
        match self {
            Fact::Complete => "completeness",
            Fact::Arranged => "tie-freedom",
        }
    }

    fn holds(self, table: &TableType) -> bool {
        match self {
            Fact::Complete => table.qualifiers.completeness == Completeness::Complete,
            Fact::Arranged => table.qualifiers.arranged == Arranged::Assumed,
        }
    }

    fn grant(self, table: &mut TableType) {
        match self {
            Fact::Complete => table.qualifiers.completeness = Completeness::Complete,
            Fact::Arranged => table.qualifiers.arranged = Arranged::Assumed,
        }
    }

    /// Whether every table of `pipe` has the fact.
    pub fn holds_on(self, pipe: &PipeTy) -> bool {
        match pipe {
            PipeTy::Table(t) => self.holds(t),
            PipeTy::Pair(a, b) => self.holds(a) && self.holds(b),
        }
    }

    pub(super) fn grant_on(self, pipe: &mut PipeTy) {
        match pipe {
            PipeTy::Table(t) => self.grant(t),
            PipeTy::Pair(a, b) => {
                self.grant(a);
                self.grant(b);
            }
        }
    }
}

/// The result of checking one pipeline expression: its type, if known;
/// the stages it came from; and every error on the way, including those of
/// stages whose output was still determined.  The type is `None` only
/// when `errs` is not empty.
pub(super) struct Checked {
    pub out: Option<PipeTy>,
    pub from: Vec<usize>,
    pub errs: Vec<TypeError>,
}

impl Checked {
    pub fn failed(errs: Vec<TypeError>) -> Checked {
        Checked {
            out: None,
            from: Vec::new(),
            errs,
        }
    }
}

impl Trace {
    pub(super) fn push(&mut self, stage: Stage) -> usize {
        self.stages.push(stage);
        self.stages.len() - 1
    }

    /// The notes a failing stage's first error carries: the table the stage
    /// received, from the stage that produced it, and for completeness,
    /// where the table stopped having it.
    pub(super) fn notes(
        &self,
        op: &str,
        from: &[usize],
        input: &PipeTy,
        missing: &[Fact],
    ) -> Vec<Note> {
        let Some(&at) = from.first() else {
            return Vec::new();
        };
        let mut received = match input {
            PipeTy::Table(t) => format!("`{op}` receives this table: {}", summary(t)),
            PipeTy::Pair(a, b) => format!(
                "`{op}` receives this pair: {}; and {}",
                summary(a),
                summary(b)
            ),
        };
        let mut notes = Vec::new();
        if missing.contains(&Fact::Complete) {
            match self.lost(at, Fact::Complete) {
                Some(Lost::At(i)) if i == at => {
                    received.push_str("; it stopped being complete at this stage");
                    received.push_str(&self.coarsened(i));
                }
                Some(Lost::At(i)) => notes.push(Note {
                    message: format!(
                        "the table stopped being complete at this stage{}",
                        self.coarsened(i)
                    ),
                    span: self.stages[i].span,
                }),
                Some(Lost::Never(i)) => {
                    let StageKind::Source(name) = &self.stages[i].kind else {
                        unreachable!("only a source has no input");
                    };
                    let text = format!("`{name}` is not known to be complete at its key");
                    if i == at {
                        received.push_str(&format!("; {text}"));
                    } else {
                        notes.push(Note {
                            message: text,
                            span: self.stages[i].span,
                        });
                    }
                }
                None => {}
            }
        }
        notes.insert(
            0,
            Note {
                message: received,
                span: self.stages[at].span,
            },
        );
        notes
    }

    /// Why stage `i` lost completeness, when it moved key columns out of
    /// the key: the fact is about the key it held at, and says nothing of
    /// the coarser key's bags (ADR 0035).  Empty otherwise.
    fn coarsened(&self, i: usize) -> String {
        let stage = &self.stages[i];
        let StageKind::Op(op) = &stage.kind else {
            return String::new();
        };
        let table = |j: usize| match self.stages[j].output.as_ref() {
            Some(PipeTy::Table(t)) => Some(t),
            _ => None,
        };
        let (Some(input), Some(output)) = (stage.inputs.first().and_then(|&j| table(j)), table(i))
        else {
            return String::new();
        };
        let kept = output.key_names();
        let moved: Vec<String> = input
            .content
            .key
            .iter()
            .filter(|c| !kept.contains(&c.name))
            .map(|c| format!("`{}`", c.name))
            .collect();
        if moved.is_empty() {
            return String::new();
        }
        format!(
            ": `{op}` moved {} out of the key, and being complete at the old \
             key says nothing of whether each bag at the new one holds every \
             row",
            moved.join(", ")
        )
    }

    /// Walk back from stage `at`, whose output lacks `fact`, to the stage
    /// that lost it, or to the source that never had it.
    fn lost(&self, at: usize, fact: Fact) -> Option<Lost> {
        let mut cur = at;
        loop {
            let stage = &self.stages[cur];
            if stage.inputs.is_empty() {
                return Some(Lost::Never(cur));
            }
            let lacking = stage.inputs.iter().copied().find(|&i| {
                self.stages[i]
                    .output
                    .as_ref()
                    .is_some_and(|o| !fact.holds_on(o))
            });
            match lacking {
                Some(i) => cur = i,
                None => return Some(Lost::At(cur)),
            }
        }
    }
}

enum Lost {
    At(usize),
    Never(usize),
}

/// A table's type in one line, in the words of the language: its key, its
/// columns, its cardinality, and, for a bag, whether it is complete.
pub fn summary(table: &TableType) -> String {
    let cols = |cols: &[crate::table::Column], optional: bool| {
        cols.iter()
            .map(|c| {
                let opt = if optional && table.qualifiers.totality.is_optional(&c.name) {
                    "?"
                } else {
                    ""
                };
                format!("{}: {}{opt}", c.name, type_name(&c.domain))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let key = if table.content.key.is_empty() {
        "no key".to_string()
    } else {
        format!("key ({})", cols(&table.content.key, false))
    };
    let columns = if table.content.columns.is_empty() {
        "no columns".to_string()
    } else {
        format!("columns ({})", cols(&table.content.columns, true))
    };
    let rows = match table.qualifiers.cardinality {
        crate::table::Cardinality::Singletons => "one row per key".to_string(),
        crate::table::Cardinality::Bag => match table.qualifiers.completeness {
            Completeness::Complete => "a bag per key, complete".to_string(),
            Completeness::Incomplete => "a bag per key, not complete".to_string(),
        },
    };
    format!("{key}, {columns}, {rows}")
}

/// A column type as a program writes it: an enum by its name.
pub fn type_name(domain: &crate::model::ColumnType) -> String {
    match domain {
        crate::model::ColumnType::Enum { name, .. } => name.clone(),
        other => crate::expr_check::domain_name(other),
    }
}
