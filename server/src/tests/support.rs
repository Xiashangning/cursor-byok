//! Validates exact libtest results used by process-isolated test drivers.

/// The exit status cannot be the verdict: libtest exits 0 for a zero-match
/// filter. Require one named passing test and one summary.
#[cfg(test)]
pub(crate) fn single_test_report(stdout: &str, name: &str) -> Result<(), String> {
    let lines: Vec<&str> = stdout.lines().map(str::trim).collect();
    if lines
        .iter()
        .filter(|line| **line == "running 1 test")
        .count()
        != 1
    {
        return Err("expected exactly one \"running 1 test\" line".into());
    }
    let ran: Vec<&&str> = lines
        .iter()
        .filter(|line| line.starts_with("test ") && line.ends_with(" ... ok"))
        .collect();
    let expected = format!("test {name} ... ok");
    match ran.as_slice() {
        [line] if **line == expected => {}
        [line] => return Err(format!("the child ran {line}, not {expected}")),
        _ => {
            return Err(format!(
                "expected exactly one passing test line, found {}",
                ran.len()
            ))
        }
    }
    let summaries: Vec<(u32, u32, u32)> = lines
        .iter()
        .filter_map(|line| libtest_counts(line))
        .collect();
    let [counts] = summaries.as_slice() else {
        return Err(format!(
            "expected exactly one \"test result: ok.\" summary line, found {}",
            summaries.len()
        ));
    };
    if *counts != (1, 0, 0) {
        return Err(format!(
            "expected 1 passed, 0 failed, 0 ignored; got {} passed, {} failed, {} ignored",
            counts.0, counts.1, counts.2
        ));
    }
    Ok(())
}

#[cfg(test)]
fn libtest_counts(line: &str) -> Option<(u32, u32, u32)> {
    let counts = line.strip_prefix("test result: ok. ")?;
    let fields: Vec<&str> = counts.split(';').map(str::trim).collect();
    let number = |unit: &str| {
        fields
            .iter()
            .find_map(|field| field.strip_suffix(unit))
            .and_then(|value| value.trim().parse().ok())
    };
    Some((number("passed")?, number("failed")?, number("ignored")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_test_report_accepts_only_the_named_passing_test() {
        let name = "app::tests::one_real_case";
        let report = |running: &str, tests: &str, summary: &str| {
            format!("\n{running}\n{tests}\n\n{summary}\n\n")
        };
        let passing = |test_name: &str| {
            report(
                "running 1 test",
                &format!("test {test_name} ... ok"),
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.00s",
            )
        };

        assert_eq!(single_test_report(&passing(name), name), Ok(()));

        let zero = report(
            "running 0 tests",
            "",
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 11 filtered out; finished in 0.00s",
        );
        assert!(single_test_report(&zero, name)
            .unwrap_err()
            .contains("running 1 test"));

        let other = report(
            "running 1 test",
            "test app::tests::another_case ... ok",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.00s",
        );
        assert!(single_test_report(&other, name)
            .unwrap_err()
            .contains("another_case"));

        let eleven = passing(name).replace("1 passed", "11 passed");
        assert!(single_test_report(&eleven, name)
            .unwrap_err()
            .contains("11 passed"));

        let two_summaries = passing(name)
            + "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.00s\n";
        assert!(single_test_report(&two_summaries, name)
            .unwrap_err()
            .contains("summary line"));

        assert!(single_test_report("running 1 test", name).is_err());

        let duplicate = passing(name) + &format!("test {name} ... ok\n");
        assert!(single_test_report(&duplicate, name)
            .unwrap_err()
            .contains("found 2"));

        let ignored = report(
            "running 1 test",
            &format!("test {name} ... ignored"),
            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 10 filtered out; finished in 0.00s",
        );
        assert!(single_test_report(&ignored, name).is_err());
    }
}
