use std::cmp::Ordering;

/// Match Alpine constraints, not semver: APK versions include revisions and suffixes.
pub(super) fn satisfies(version: &str, constraint: &str) -> bool {
    let constraint = constraint.trim();
    if constraint.is_empty() {
        return true;
    }
    let Some((op, required)) = [">=", "<=", "=~", "=", ">", "<", "~"]
        .into_iter()
        .find_map(|op| {
            constraint
                .strip_prefix(op)
                .map(|required| (op, required.trim()))
        })
    else {
        return false;
    };
    let (Some(actual), Some(required)) = (tokens(version), tokens(required)) else {
        return false;
    };
    if matches!(op, "~" | "=~") {
        // APK fuzzy comparisons stop when either version's shared components end.
        return actual
            .iter()
            .zip(&required)
            .take_while(|(a, b)| a.0 == b.0)
            .all(|(a, b)| a == b);
    }
    let ordering = compare(&actual, &required);
    match op {
        "=" => ordering == Ordering::Equal,
        ">" => ordering == Ordering::Greater,
        "<" => ordering == Ordering::Less,
        ">=" => ordering != Ordering::Less,
        "<=" => ordering != Ordering::Greater,
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Number,
    Letter,
    Suffix,
    SuffixNumber,
    Revision,
}

// Zero-prefixed dotted numbers sort before positive integers, then by their text.
type Token<'a> = (Kind, i64, &'a str);

fn number<'a>(rest: &mut &'a str) -> Option<(&'a str, i64)> {
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let digits = &rest[..end];
    let value = digits.parse().ok()?;
    *rest = &rest[end..];
    Some((digits, value))
}

fn tokens(mut rest: &str) -> Option<Vec<Token<'_>>> {
    let mut parts = vec![(Kind::Number, number(&mut rest)?.1, "")];
    let mut after_letter = false;
    loop {
        if !after_letter && rest.starts_with('.') {
            rest = &rest[1..];
            let (digits, value) = number(&mut rest)?;
            // Dotted components starting with zero sort as fractional components.
            if digits.starts_with('0') {
                parts.push((Kind::Number, 0, digits));
            } else {
                parts.push((Kind::Number, value, ""));
            }
        } else if !after_letter && rest.as_bytes().first().is_some_and(u8::is_ascii_lowercase) {
            parts.push((Kind::Letter, i64::from(rest.as_bytes()[0]), ""));
            rest = &rest[1..];
            after_letter = true;
        } else if after_letter && rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            parts.push((Kind::Number, number(&mut rest)?.1, ""));
            after_letter = false;
        } else {
            break;
        }
    }
    while let Some(next) = rest.strip_prefix('_') {
        rest = next;
        let end = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        let rank = match &rest[..end] {
            "alpha" => -4,
            "beta" => -3,
            "pre" => -2,
            "rc" => -1,
            "cvs" => 0,
            "svn" => 1,
            "git" => 2,
            "hg" => 3,
            "p" => 4,
            _ => return None,
        };
        parts.push((Kind::Suffix, rank, ""));
        rest = &rest[end..];
        if rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            parts.push((Kind::SuffixNumber, number(&mut rest)?.1, ""));
        }
    }
    if let Some(next) = rest.strip_prefix("-r") {
        rest = next;
        parts.push((Kind::Revision, number(&mut rest)?.1, ""));
    }
    rest.is_empty().then_some(parts)
}

fn compare(actual: &[Token], required: &[Token]) -> Ordering {
    let common = actual
        .iter()
        .zip(required)
        .take_while(|(a, b)| a == b)
        .count();
    let actual = &actual[common..];
    let required = &required[common..];
    match (actual.first(), required.first()) {
        (Some(a), Some(b)) if a.0 == b.0 => a.cmp(b),
        (Some((Kind::Suffix, rank, _)), _) if *rank < 0 => Ordering::Less,
        (_, Some((Kind::Suffix, rank, _))) if *rank < 0 => Ordering::Greater,
        (Some(a), Some(b)) => b.0.cmp(&a.0),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_apk_ordering_and_operators() {
        for (version, constraint, expected) in [
            ("1", ">=2", false),
            ("10", ">=2", true),
            ("2", ">=2", true),
            ("2", ">2", false),
            ("2", "<=2", true),
            ("2", "<2", false),
            ("2", "=2", true),
            ("2.1", "=2", false),
            ("2.0-r10", ">2.0-r9", true),
            ("2.0_rc1", "<2.0", true),
            ("2.0_p1", ">2.0", true),
            ("2.0_alpha1", "<2.0_beta1", true),
            ("2.0_pre1", "<2.0_rc1", true),
            ("2.0_git1", ">2.0", true),
            ("2.0a", ">2.0", true),
            ("2.0a1.1", ">2.0a1", true),
            ("2.0_alpha_pre2", "<2.0_alpha", true),
            ("2.0-r0", ">2.0", true),
            ("2.01", "<2.1", true),
            ("2.001", "<2.01", true),
            ("2.010", "<2.02", true),
            ("2.02", ">2.010", true),
            ("2.10", ">2.2", true),
            ("2.0.3-r1", "~2.0", true),
            ("2.0.3-r1", "=~2.0", true),
            ("2.01", "~2.0", false),
            ("2.0", "~2.0.3", true),
            ("2.0_rc1", "~2.0.3", true),
            ("2.1", "~2.0", false),
            ("2", ">=", false),
            ("", ">=2", false),
            ("2bad", ">=2", false),
            ("2", ">=999999999999999999999", false),
        ] {
            assert_eq!(
                satisfies(version, constraint),
                expected,
                "{version} {constraint}"
            );
        }
    }
}
