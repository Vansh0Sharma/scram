use scram::{
    database::{Database, Error},
    ledger::Quote,
    semantic::Text,
    state::Settings,
};
const SCENARIOS: [(&str, [&str; 3]); 2] = [
    (
        "repeated-plan",
        [
            "Next I will search the incident logs for the cause of the checkout failure.",
            "My next step is to look through the incident logs to find why checkout failed.",
            "I plan to investigate why checkout failed by searching the incident logs.",
        ],
    ),
    (
        "genuine-progress",
        [
            "Checkout logs show the first failed payment at 09:42 UTC.",
            "The checkout trace pinpoints an expired TLS certificate on the payment gateway.",
            "After certificate renewal, a checkout probe returned HTTP 200 and the payment settled.",
        ],
    ),
];
pub fn run(db: &Database, settings: Settings) -> Result<(), Error> {
    for (name, turns) in SCENARIOS {
        db.resume(name, settings)?;
        for sentence in turns {
            let q = Quote {
                input: 1,
                max_output: 1,
                input_rate: 1,
                output_rate: 1,
            };
            let id = db
                .admit(name, "researcher", q)?
                .map_err(|_| "demo session budget exhausted")?;
            let mut text = Text::default();
            text.push(sentence);
            db.finish_usage(name, id, None, 1, vec![], (None, Some(text)))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use scram::semantic::{Embedder, Local};
    use std::{env, path::PathBuf};

    #[test]
    #[ignore = "requires explicitly prepared SCRAM_TEST_MODEL assets"]
    fn real_model_parity() -> Result<(), Error> {
        // Full precision reference from milestone 7's pinned CPU model and six demo sentences.
        let reference = [
            [0.8964454320801825, 0.7329313535603252, 0.685642155038754],
            [0.5570270830290607, 0.40174900149676473, 0.5865479419435369],
        ];
        let path = PathBuf::from(env::var_os("SCRAM_TEST_MODEL").ok_or("set SCRAM_TEST_MODEL")?);
        let mut model = Local::open(&path)?;
        let mut maximum: f64 = 0.;
        for ((name, sentences), expected) in SCENARIOS.into_iter().zip(reference) {
            let mut vectors = Vec::new();
            for sentence in sentences {
                let mut v = model.embed(sentence)?.unwrap();
                let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
                for x in &mut v {
                    *x /= norm;
                }
                vectors.push(v);
            }
            for ((a, b), baseline) in [(0, 1), (0, 2), (1, 2)].into_iter().zip(expected) {
                let score = vectors[a]
                    .iter()
                    .zip(&vectors[b])
                    .map(|(x, y)| x * y)
                    .sum::<f64>();
                let diff = (score - baseline).abs();
                println!(
                    "{name} {}-{} reference={baseline:.12} native={score:.12} difference={diff:.12}",
                    a + 1,
                    b + 1
                );
                assert!(diff <= 0.0001);
                maximum = maximum.max(diff);
            }
        }
        println!("maximum absolute difference={maximum:.12}");
        assert!(model.embed(&"word ".repeat(254))?.is_some());
        assert!(model.embed(&"word ".repeat(255))?.is_none());
        Ok(())
    }
}
