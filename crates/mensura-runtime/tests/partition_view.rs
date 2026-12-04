//! A partition's parts at runtime (ADR 0050): each part is the source's
//! rows of that part, a training statistic is computed from the training
//! part alone, and the test features read it.

use mensura_runtime::{SqliteBackend, StorageBackend, Value, materialize_views};

const SOURCE: &str = r#"
import bag

unit Patient {
  cohort: string
  id: int
}

store patients {
  unit { Patient }
  attr { age: real }
}

partition by_patient {
  source { patients }
  parts {
    train { |k| k.id < 500 }
    test { otherwise }
  }
  flow { train -> test }
}

view train_mean {
  by_patient.train |> demote id
                   |> assume { complete }
                   |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
                   |> require { confined by_patient.train }
}

view test_features {
  by_patient.test |> lookup train_mean |k, r| (.cohort = k.cohort)
                  |> flat_map |_, r| (.age = r.age - (r.mean_age ?? 0.0))
                  |> require { confined by_patient.test; supported by_patient.test }
}
"#;

#[test]
fn a_test_part_is_centred_by_the_training_mean() {
    let tokens = mensura_syntax::tokenize(SOURCE).expect("should lex");
    let program = mensura_syntax::parse(&tokens).expect("should parse");
    let program = mensura_types::resolve(&program).expect("should resolve");

    let mut db = SqliteBackend::open_in_memory().unwrap();
    for schema in &program.schemas {
        db.ensure_store(schema).unwrap();
    }
    // Training patients of `north` have ages 20 and 40 (mean 30); the test
    // patient of `north` is 90, which must not move the mean.
    db.execute_sql(
        r#"INSERT INTO "patients" VALUES
             ('north', 1, 20.0),
             ('north', 2, 40.0),
             ('north', 600, 90.0),
             ('south', 3, 10.0),
             ('south', 700, 16.0);"#,
    )
    .unwrap();

    let materialized = materialize_views(&mut db, &program).unwrap().views;
    assert_eq!(
        materialized,
        vec![
            ("train_mean".to_string(), 2),
            ("test_features".to_string(), 2),
        ]
    );

    let view = program
        .views
        .iter()
        .find(|v| v.name == "test_features")
        .unwrap();
    let rows = db.scan(&view.shape()).unwrap();
    assert_eq!(
        rows,
        vec![
            vec![
                Value::String("north".into()),
                Value::Int(600),
                Value::Real(60.0)
            ],
            vec![
                Value::String("south".into()),
                Value::Int(700),
                Value::Real(6.0)
            ],
        ]
    );
}
