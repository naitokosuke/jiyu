use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use crate::Check;

const MARKER: &str = "measured: ";

const MARGIN: f64 = 0.25;

#[derive(Debug, PartialEq)]
struct Measurement {
    name: String,
    value: f64,
    unit: String,
}

pub(crate) fn output() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/measurements.tsv")
}

pub(crate) fn run(cargo: &str, check: &Check) -> ExitCode {
    let started = Instant::now();
    eprintln!("==> {}: cargo {}", check.name, check.args.join(" "));
    let mut child = match Command::new(cargo)
        .args(check.args)
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("✗ {} could not run: {err}", check.name);
            return ExitCode::FAILURE;
        }
    };
    let mut measured = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            println!("{line}");
            measured.extend(parse_line(&line));
        }
    }
    let status = child.wait();
    let path = output();
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, to_tsv(&measured)))
    {
        eprintln!("✗ could not write {}: {err}", path.display());
        return ExitCode::FAILURE;
    }
    eprintln!("wrote {} measurements to {}", measured.len(), path.display());
    match status {
        Ok(status) if status.success() => {
            eprintln!("✓ measure: {} passed in {:.0?}", check.name, started.elapsed());
            ExitCode::SUCCESS
        }
        Ok(status) => {
            eprintln!("✗ {} failed ({status})", check.name);
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("✗ {} could not run: {err}", check.name);
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn compare(args: &[String]) -> ExitCode {
    let [base, head] = args else {
        eprintln!("usage: cargo xtask measure-compare <main's measurements.tsv> <this one's>");
        return ExitCode::FAILURE;
    };
    let base = std::fs::read_to_string(base).unwrap_or_default();
    let head = match std::fs::read_to_string(head) {
        Ok(head) => head,
        Err(err) => {
            eprintln!("✗ could not read {head}: {err}");
            return ExitCode::FAILURE;
        }
    };
    print!("{}", table(&parse_tsv(&base), &parse_tsv(&head)));
    ExitCode::SUCCESS
}

fn parse_line(line: &str) -> Option<Measurement> {
    let (name, rest) = line.strip_prefix(MARKER)?.split_once(" = ")?;
    let (value, unit) = rest.trim().split_once(' ')?;
    Some(Measurement {
        name: name.trim().to_owned(),
        value: value.parse().ok()?,
        unit: unit.trim().to_owned(),
    })
}

fn to_tsv(measured: &[Measurement]) -> String {
    let mut out = String::new();
    for m in measured {
        let _ = writeln!(out, "{}\t{}\t{}", m.name, m.value, m.unit);
    }
    out
}

fn parse_tsv(text: &str) -> Vec<Measurement> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (Some(name), Some(value), Some(unit), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return None;
            };
            Some(Measurement {
                name: name.to_owned(),
                value: value.parse().ok()?,
                unit: unit.to_owned(),
            })
        })
        .collect()
}

fn regressed(base: f64, head: f64) -> bool {
    base > 0.0 && head > base * (1.0 + MARGIN)
}

fn table(base: &[Measurement], head: &[Measurement]) -> String {
    let base: BTreeMap<&str, f64> = base.iter().map(|m| (m.name.as_str(), m.value)).collect();
    let mut out = String::from("## Measurements\n\n");
    if base.is_empty() {
        out.push_str("No measurements from main to compare with.\n\n");
    }
    let mut regressions = 0;
    let mut rows = String::new();
    for m in head {
        let (was, change, flag) = match base.get(m.name.as_str()) {
            Some(&was) => {
                let change = if was > 0.0 {
                    format!("{:+.1}%", (m.value - was) / was * 100.0)
                } else {
                    "-".to_owned()
                };
                let flag = if regressed(was, m.value) {
                    regressions += 1;
                    "regression"
                } else {
                    ""
                };
                (format!("{was}"), change, flag)
            }
            None => ("-".to_owned(), "new".to_owned(), ""),
        };
        let _ = writeln!(
            rows,
            "| {} | {was} | {} | {} | {change} | {flag} |",
            m.name, m.value, m.unit
        );
    }
    if !base.is_empty() {
        let _ = writeln!(
            out,
            "{regressions} of {} measurements grew by more than {:.0}% against main (lower is better; shared runners are noisy, so this does not fail the job).\n",
            head.len(),
            MARGIN * 100.0
        );
    }
    out.push_str("| Measurement | main | this | unit | change | |\n|---|---:|---:|---|---:|---|\n");
    out.push_str(&rows);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, value: f64, unit: &str) -> Measurement {
        Measurement {
            name: name.to_owned(),
            value,
            unit: unit.to_owned(),
        }
    }

    #[test]
    fn a_marked_line_is_read_and_others_are_not() {
        assert_eq!(
            parse_line("measured: plain HTTP, added median = 12.5 µs"),
            Some(m("plain HTTP, added median", 12.5, "µs"))
        );
        assert_eq!(parse_line("plain HTTP (500 requests): straight median 3µs"), None);
        assert_eq!(parse_line("measured: no value = fast µs"), None);
        assert_eq!(parse_line("measured: no unit = 3"), None);
    }

    #[test]
    fn the_file_reads_back_what_was_written() {
        let measured = vec![m("a, median", 1.25, "ms"), m("b", 300.0, "bytes")];
        assert_eq!(parse_tsv(&to_tsv(&measured)), measured);
        assert_eq!(parse_tsv("broken\nx\t1\n\ny\tz\tms\n"), vec![]);
    }

    #[test]
    fn only_growth_past_the_margin_is_a_regression() {
        assert!(!regressed(100.0, 125.0));
        assert!(regressed(100.0, 126.0));
        assert!(!regressed(100.0, 50.0));
        assert!(!regressed(0.0, 10.0));
    }

    #[test]
    fn the_table_flags_regressions_and_marks_new_measurements() {
        let base = [m("fast", 10.0, "µs"), m("steady", 100.0, "MB")];
        let head = [
            m("fast", 20.0, "µs"),
            m("steady", 101.0, "MB"),
            m("fresh", 1.0, "%"),
        ];
        let table = table(&base, &head);
        assert!(
            table.contains("1 of 3 measurements grew by more than 25%"),
            "{table}"
        );
        assert!(
            table.contains("| fast | 10 | 20 | µs | +100.0% | regression |"),
            "{table}"
        );
        assert!(
            table.contains("| steady | 100 | 101 | MB | +1.0% |  |"),
            "{table}"
        );
        assert!(table.contains("| fresh | - | 1 | % | new |  |"), "{table}");
    }

    #[test]
    fn without_main_the_table_lists_this_run_alone() {
        let table = table(&[], &[m("fast", 20.0, "µs")]);
        assert!(table.contains("No measurements from main"), "{table}");
        assert!(table.contains("| fast | - | 20 | µs | new |  |"), "{table}");
    }
}
