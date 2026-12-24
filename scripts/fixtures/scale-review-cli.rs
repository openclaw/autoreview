// Deterministic consumer for measuring capture and delivery. Every source row
// has a fixed width so missing, corrupted or duplicate bytes fail the fixture.
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::{env, path::Path};

fn main() {
    let args: Vec<_> = env::args_os().collect();
    if args.iter().any(|a| a == "--version") {
        println!("scale fixture");
        return;
    }
    let last = args
        .iter()
        .position(|a| a == "--output-last-message")
        .unwrap()
        + 1;
    let mut prompt = String::new();
    io::stdin().read_to_string(&mut prompt).unwrap();
    assert!(prompt.len() <= 512000);
    assert_eq!(prompt.matches("# Dataset: evidence.txt\n[Dataset byte offset: 0]\nSynthetic contract: preserve every changed source line.\n").count(), 1);
    let mut before = 0;
    let mut after = 0;
    for row in prompt.split_inclusive('\n') {
        for (prefix, count) in [("-before ", &mut before), ("+after ", &mut after)] {
            if let Some(body) = row.strip_prefix(prefix) {
                assert_eq!(row.len(), 129);
                assert!(body.strip_suffix('\n').unwrap().bytes().all(|b| b == b'x'));
                *count += 1;
            }
        }
    }
    let log = Path::new(env!("SCALE_RECEIPTS"));
    writeln!(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap(),
        "{} {before} {after}",
        prompt.len()
    )
    .unwrap();
    fs::write(&args[last], r#"{"findings":[],"review_completion":"complete","overall_correctness":"patch is correct","overall_explanation":"Consumed assigned synthetic source.","overall_confidence":1}"#).unwrap();
    println!(
        r#"{{"type":"turn.completed","usage":{{"input_tokens":1,"output_tokens":1,"cached_input_tokens":0}}}}"#
    );
}
