//! Ordering of explorer entries: folders first, then a case-insensitive
//! natural sort so that `file2` comes before `file10`.

use std::cmp::Ordering;

/// Case-insensitive natural ordering of two names.
///
/// Runs of ASCII digits compare by numeric value (of any length, without
/// overflow). Everything else compares by lowercased character. Names that
/// are equal under those rules fall back to a plain comparison so the order
/// is total and deterministic.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else {
            // One is a prefix of the other (or both ended).
            return x.len().cmp(&y.len()).then_with(|| a.cmp(b));
        };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let (run_x, rest_x) = split_digits(x);
            let (run_y, rest_y) = split_digits(y);
            let (num_x, num_y) = (run_x.trim_start_matches('0'), run_y.trim_start_matches('0'));
            // Without leading zeros a longer run is a larger number, and runs
            // of equal length compare digit by digit.
            let ord = num_x.len().cmp(&num_y.len()).then_with(|| num_x.cmp(num_y));
            if ord != Ordering::Equal {
                return ord;
            }
            (x, y) = (rest_x, rest_y);
        } else {
            let ord = c.to_lowercase().cmp(d.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
        }
    }
}

/// Split the leading run of ASCII digits off `s`.
fn split_digits(s: &str) -> (&str, &str) {
    let end = s.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(s.len());
    // Digits are single bytes, so `end` is a character boundary.
    s.split_at(end)
}

/// Ordering of two directory entries: folders before files, then
/// [`natural_cmp`] on the names.
pub fn entry_cmp(a_is_dir: bool, a_name: &str, b_is_dir: bool, b_name: &str) -> Ordering {
    b_is_dir.cmp(&a_is_dir).then_with(|| natural_cmp(a_name, b_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut v: Vec<&str>) -> Vec<&str> {
        v.sort_by(|a, b| natural_cmp(a, b));
        v
    }

    #[test]
    fn numbers_compare_by_value() {
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(
            sorted(vec!["file10.txt", "file2.txt", "file1.txt", "file20.txt"]),
            vec!["file1.txt", "file2.txt", "file10.txt", "file20.txt"]
        );
        assert_eq!(sorted(vec!["v1.10.0", "v1.9.0", "v1.2.10"]), vec!["v1.2.10", "v1.9.0", "v1.10.0"]);
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        let a = format!("x{}", "9".repeat(60));
        let b = format!("x1{}", "0".repeat(60));
        assert_eq!(natural_cmp(&a, &b), Ordering::Less);
    }

    #[test]
    fn leading_zeros() {
        assert_eq!(natural_cmp("a007", "a8"), Ordering::Less);
        assert_eq!(natural_cmp("a010", "a9"), Ordering::Greater);
        // Same value: deterministic, not Equal.
        assert_ne!(natural_cmp("a01", "a1"), Ordering::Equal);
        assert_eq!(natural_cmp("a01", "a1"), natural_cmp("a1", "a01").reverse());
    }

    #[test]
    fn case_insensitive_but_total() {
        assert_eq!(sorted(vec!["b", "A", "a", "B"]), vec!["A", "a", "B", "b"]);
        assert_eq!(natural_cmp("readme", "README"), natural_cmp("README", "readme").reverse());
        assert_eq!(natural_cmp("same", "same"), Ordering::Equal);
        assert_eq!(sorted(vec!["Zeta", "alpha", "Beta"]), vec!["alpha", "Beta", "Zeta"]);
    }

    #[test]
    fn prefixes_and_unicode() {
        assert_eq!(natural_cmp("a", "ab"), Ordering::Less);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
        assert_eq!(natural_cmp("Éclair", "éclair2"), Ordering::Less);
        assert_eq!(sorted(vec!["日本2", "日本10", "日本1"]), vec!["日本1", "日本2", "日本10"]);
    }

    #[test]
    fn digits_versus_letters() {
        assert_eq!(natural_cmp("1abc", "abc"), Ordering::Less);
        assert_eq!(natural_cmp("a1", "aa"), Ordering::Less);
    }

    #[test]
    fn dirs_first() {
        let mut v = vec![(false, "a.txt"), (true, "zdir"), (true, "Dir2"), (false, "B.txt"), (true, "dir10")];
        v.sort_by(|a, b| entry_cmp(a.0, a.1, b.0, b.1));
        assert_eq!(
            v,
            vec![(true, "Dir2"), (true, "dir10"), (true, "zdir"), (false, "a.txt"), (false, "B.txt")]
        );
    }
}
