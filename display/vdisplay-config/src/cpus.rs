//! The CPU cores vdisplay runs on (vstack#51, cam1 finding 10.12.2026): the config's `cpus` as a
//! list of core numbers, its rules, and the text an operator types and reads ("0-1", "0,2").
//! Pure: the service applies the set with `sched_setaffinity`, the page edits it as text.

/// Core numbers run 0..`CPUS_MAX` - 1: the size of the kernel's `cpu_set_t` the service passes.
pub const CPUS_MAX: u32 = 1024;

/// The rules a `cpus` list must meet (`None` = every core the service was started with); the
/// message names the field.
pub fn validate(cpus: Option<&[u32]>) -> Result<(), String> {
    let Some(list) = cpus else {
        return Ok(());
    };
    if list.is_empty() {
        return Err(
            "cpus: empty (null = every core the service was started with, or name at least one)"
                .into(),
        );
    }
    for (i, &c) in list.iter().enumerate() {
        if c >= CPUS_MAX {
            return Err(format!("cpus: core {c} outside 0..{}", CPUS_MAX - 1));
        }
        if list[..i].contains(&c) {
            return Err(format!("cpus: core {c} listed twice"));
        }
    }
    Ok(())
}

/// A core list as an operator reads it: runs of consecutive cores as `a-b`, the rest by
/// commas, in the list's own order (`[0, 1, 3]` -> `0-1,3`); empty for `None`.
pub fn list_text(cpus: Option<&[u32]>) -> String {
    let Some(list) = cpus else {
        return String::new();
    };
    // runs of consecutive cores; no index arithmetic, so no mutant loops for ever
    list.chunk_by(|a, b| a.checked_add(1) == Some(*b))
        .map(|run| match run {
            [one] => one.to_string(),
            [first, .., last] => format!("{first}-{last}"),
            [] => unreachable!("chunk_by never yields an empty run"),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The text an operator typed (`0,1`, `0-1`, `0-1, 3`) as a core list; blank = `None` (every
/// core the service was started with). Each error names `cpus`. Duplicates are kept for
/// [`validate`] to name.
pub fn parse_list(text: &str) -> Result<Option<Vec<u32>>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let bad = || format!("cpus {text:?}: expected core numbers such as 0,1 or 0-1 (blank = all)");
    let core = |t: &str| -> Result<u32, String> {
        let t = t.trim();
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let n: u32 = t.parse().map_err(|_| bad())?;
        if n >= CPUS_MAX {
            return Err(format!(
                "cpus {text:?}: core {n} outside 0..{}",
                CPUS_MAX - 1
            ));
        }
        Ok(n)
    };
    let mut out = Vec::new();
    for item in text.split(',') {
        match item.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (core(a)?, core(b)?);
                if a > b {
                    return Err(format!(
                        "cpus {text:?}: the range {a}-{b} runs high to low (write {b}-{a})"
                    ));
                }
                out.extend(a..=b);
            }
            None => out.push(core(item)?),
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_valid_when_non_empty_unique_and_in_range() {
        assert_eq!(validate(None), Ok(()));
        assert_eq!(validate(Some(&[0, 1])), Ok(()));
        assert_eq!(validate(Some(&[CPUS_MAX - 1])), Ok(()));
        assert!(validate(Some(&[])).unwrap_err().starts_with("cpus: empty"));
        assert_eq!(
            validate(Some(&[1, 0, 1])),
            Err("cpus: core 1 listed twice".into())
        );
        assert_eq!(
            validate(Some(&[CPUS_MAX])),
            Err("cpus: core 1024 outside 0..1023".into())
        );
    }

    #[test]
    fn a_list_reads_as_ranges_in_its_own_order() {
        assert_eq!(list_text(None), "");
        assert_eq!(list_text(Some(&[0, 1])), "0-1");
        assert_eq!(list_text(Some(&[0])), "0");
        assert_eq!(list_text(Some(&[0, 1, 2, 5, 7, 8])), "0-2,5,7-8");
        assert_eq!(list_text(Some(&[3, 1, 2])), "3,1-2");
        assert_eq!(list_text(Some(&[u32::MAX, 0])), "4294967295,0");
    }

    #[test]
    fn typed_text_becomes_the_list_and_round_trips() {
        assert_eq!(parse_list(""), Ok(None));
        assert_eq!(parse_list("  "), Ok(None));
        assert_eq!(parse_list("0-1"), Ok(Some(vec![0, 1])));
        assert_eq!(parse_list(" 0 , 1 "), Ok(Some(vec![0, 1])));
        assert_eq!(parse_list("0-2, 5,7 - 8"), Ok(Some(vec![0, 1, 2, 5, 7, 8])));
        assert_eq!(parse_list("2-2"), Ok(Some(vec![2])));
        assert_eq!(parse_list("1023"), Ok(Some(vec![1023])));
        // duplicates are left for validate to name
        assert_eq!(parse_list("0,0"), Ok(Some(vec![0, 0])));
        for l in [vec![0, 1], vec![3, 1, 2], vec![0, 2, 4], vec![5]] {
            assert_eq!(parse_list(&list_text(Some(&l))), Ok(Some(l)));
        }
    }

    #[test]
    fn bad_text_is_refused_by_name() {
        for t in ["x", "0,", ",1", "1-", "-1", "0-1-2", "+1", "1.5", "0 1"] {
            let e = parse_list(t).unwrap_err();
            assert!(e.starts_with("cpus "), "{t}: {e}");
            assert!(e.contains("expected core numbers"), "{t}: {e}");
        }
        assert_eq!(
            parse_list("3-1").unwrap_err(),
            "cpus \"3-1\": the range 3-1 runs high to low (write 1-3)"
        );
        assert_eq!(
            parse_list("0-1024").unwrap_err(),
            "cpus \"0-1024\": core 1024 outside 0..1023"
        );
        assert_eq!(
            parse_list("99999999999").unwrap_err(),
            "cpus \"99999999999\": expected core numbers such as 0,1 or 0-1 (blank = all)"
        );
    }
}
