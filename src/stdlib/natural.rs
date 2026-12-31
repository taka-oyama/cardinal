//! The order of texts by the value of the numbers in them, for `str.natural`.

/// Two keys, which are compared byte by byte, the second only if the first are the same.
///
/// In the first, each run of digits is a `0`, the number of its digits without the zeros at its start, and those
/// digits. A `0` stands nowhere else, so a number meets either another one, or what a digit would be compared
/// with. The second holds how many zeros were left out of each run, so that only equal texts have equal keys.
pub fn keys(text: &str) -> (Vec<u8>, Vec<u8>) {
    let (mut key, mut zeros) = (Vec::with_capacity(text.len() + 8), Vec::new());
    let mut rest = text.as_bytes();
    while let Some(first) = rest.first() {
        // The bytes of other characters in UTF-8 are never digits.
        let digits = first.is_ascii_digit();
        let end = rest.iter().position(|b| b.is_ascii_digit() != digits);
        let (run, more) = rest.split_at(end.unwrap_or(rest.len()));
        rest = more;
        if digits {
            let start = run.iter().position(|b| *b != b'0').unwrap_or(run.len());
            key.push(b'0');
            push_count(&mut key, run.len() - start);
            key.extend_from_slice(&run[start..]);
            push_count(&mut zeros, start);
        } else {
            key.extend_from_slice(run);
        }
    }
    (key, zeros)
}

/// Adds a number so that the bytes of a larger one come later.
fn push_count(to: &mut Vec<u8>, n: usize) {
    match u8::try_from(n) {
        Ok(n) if n < u8::MAX => to.push(n),
        _ => {
            to.push(u8::MAX);
            to.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::keys;
    use std::cmp::Ordering;

    /// The same order, worked out part by part.
    fn compare(a: &str, b: &str) -> Ordering {
        let (mut x, mut y) = (a, b);
        while let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) {
            let order = if c.is_ascii_digit() && d.is_ascii_digit() {
                let number = |s: &mut &str| {
                    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
                    let n: u128 = s[..end].parse().unwrap();
                    *s = &s[end..];
                    n
                };
                number(&mut x).cmp(&number(&mut y))
            } else {
                (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
                c.cmp(&d)
            };
            if order.is_ne() {
                return order;
            }
        }
        let zeros = |s: &str| -> Vec<usize> {
            let runs = s.split(|c: char| !c.is_ascii_digit()).filter(|r| !r.is_empty());
            runs.map(|r| r.len() - r.trim_start_matches('0').len()).collect()
        };
        x.len().cmp(&y.len()).then_with(|| zeros(a).cmp(&zeros(b)))
    }

    #[test]
    fn all_short_texts() {
        let mut texts = vec![String::new()];
        for i in 0.. {
            if texts[i].chars().count() == 4 {
                break;
            }
            for c in ['/', '0', '1', '9', 'é'] {
                texts.push(format!("{}{c}", texts[i]));
            }
        }
        for a in &texts {
            for b in &texts {
                assert_eq!(keys(a).cmp(&keys(b)), compare(a, b), "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn long_numbers() {
        let nines = |n| "9".repeat(n);
        let one = |zeros| format!("1{}", "0".repeat(zeros));
        for n in [1, 253, 254, 255, 256, 257, 70_000] {
            assert!(keys(&nines(n)) < keys(&one(n)), "{n}");
            assert!(keys(&("0".repeat(n) + "1")) < keys(&("0".repeat(n + 1) + "1")), "{n}");
        }
    }
}
