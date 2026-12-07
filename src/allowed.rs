//! The allowed values a `KEY_ALL` property declares for `KEY`, as Org reads
//! and writes them.
//!
//! Org reads the value as a list of Lisp atoms
//! (`org-property-get-allowed-values`): a string in double quotes holds
//! spaces, a number is read as a number and given back in Emacs's own
//! spelling, a symbol by its name, anything else as `???`; the atom
//! `:ETC` is no value but says that values outside the list are allowed
//! too. [`AllowedValues::read`] reads a value that way and
//! [`allowed_values_value`] writes one so that it reads back the same.

use crate::OperationError;

/// The values a `KEY_ALL` property allows for `KEY`, in their order, and
/// whether other values are allowed too (`:ETC`).
///
/// ```
/// use orgcst::{AllowedValues, allowed_values_value};
///
/// let read = AllowedValues::read(r#"kitchen "the hall" :ETC"#);
/// assert_eq!(read.values(), ["kitchen", "the hall"]);
/// assert!(read.others_allowed());
/// assert_eq!(allowed_values_value(&read).unwrap(), r#"kitchen "the hall" :ETC"#);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct AllowedValues {
    values: Vec<String>,
    others: bool,
}

/// The atom that allows values outside the list.
const OTHERS: &str = ":ETC";

impl AllowedValues {
    /// Values in this order, other values allowed or not.
    #[must_use]
    pub fn new(values: impl IntoIterator<Item = impl Into<String>>, others_allowed: bool) -> Self {
        Self {
            values: values.into_iter().map(Into::into).collect(),
            others: others_allowed,
        }
    }

    /// A `KEY_ALL` value as Org reads it: whitespace-separated atoms, a
    /// string in double quotes with `\` escaping the next character, a
    /// `;` beginning a comment to the end of the line, a number in Emacs's
    /// spelling (`007` is `7`, `1e3` is `1000.0`), a parenthesised or
    /// quoted form as `???`, and `:ETC`, as a symbol or a string, allowing
    /// other values. Reading never fails: a string left open runs to the
    /// end.
    #[must_use]
    pub fn read(value: &str) -> Self {
        let mut values = Vec::new();
        let mut others = false;
        for atom in atoms(value) {
            let text = match atom {
                Atom::Str(s) => s,
                Atom::Sym(s) => number(&s).unwrap_or(s),
                Atom::Form => "???".to_owned(),
            };
            if text == OTHERS {
                others = true;
            } else {
                values.push(text);
            }
        }
        Self { values, others }
    }

    /// The allowed values, in order.
    #[must_use]
    pub fn values(&self) -> &[String] {
        &self.values
    }

    /// Whether values outside the list are allowed too (`:ETC`).
    #[must_use]
    pub fn others_allowed(&self) -> bool {
        self.others
    }
}

/// A `KEY_ALL` value as Org writes it: each value bare where Org reads it
/// back as the same text, else in double quotes with `"` and `\` escaped,
/// and `:ETC` last where other values are allowed. What
/// [`AllowedValues::read`] reads back.
///
/// # Errors
///
/// [`OperationError::InvalidPropertyValue`] for a value with a line break,
/// a value `:ETC` (Org reads it as allowing others, never as a value), or
/// no values and no `:ETC`: a line that allows nothing is taken out
/// instead.
pub fn allowed_values_value(allowed: &AllowedValues) -> Result<String, OperationError> {
    let refused = |v: &str| OperationError::InvalidPropertyValue(v.to_owned());
    if allowed.values.is_empty() && !allowed.others {
        return Err(refused(""));
    }
    let mut words = Vec::with_capacity(allowed.values.len() + 1);
    for v in &allowed.values {
        if v.contains(['\n', '\r']) || v == OTHERS {
            return Err(refused(v));
        }
        // `?a` is a character, `#x10` a number and `.` no atom to Emacs.
        let bare = !v.is_empty()
            && !v.starts_with(['?', '#'])
            && v != "."
            && matches!(atoms(v).as_slice(), [Atom::Sym(s)] if s == v)
            && number(v).is_none_or(|n| n == *v);
        words.push(if bare {
            v.clone()
        } else {
            let mut quoted = String::with_capacity(v.len() + 2);
            quoted.push('"');
            for c in v.chars() {
                if matches!(c, '"' | '\\') {
                    quoted.push('\\');
                }
                quoted.push(c);
            }
            quoted.push('"');
            quoted
        });
    }
    if allowed.others {
        words.push(OTHERS.to_owned());
    }
    Ok(words.join(" "))
}

/// One Lisp atom of a `KEY_ALL` value.
#[derive(Debug, PartialEq, Eq)]
enum Atom {
    /// A string in double quotes, its escapes read.
    Str(String),
    /// A symbol or a number, as written, escapes read.
    Sym(String),
    /// A list, a vector or a quoted form, which Org gives as `???`.
    Form,
}

/// The atoms of `text` as Emacs's reader reads them between parentheses.
fn atoms(text: &str) -> Vec<Atom> {
    let mut chars = text.chars().peekable();
    let mut out = Vec::new();
    while let Some(atom) = next_atom(&mut chars) {
        out.push(atom);
    }
    out
}

/// The next atom of `chars`, past whitespace and comments.
fn next_atom(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<Atom> {
    loop {
        let c = *chars.peek()?;
        if c.is_whitespace() || matches!(c, ')' | ']') {
            // A stray close: the reader stops at it; nothing follows.
            chars.next();
            continue;
        }
        if c == ';' {
            // A comment to the end of the line.
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
            continue;
        }
        break;
    }
    let c = chars.next()?;
    Some(match c {
        '"' => {
            let mut s = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => {
                        if let Some(n) = chars.next() {
                            s.push(n);
                        }
                    }
                    _ => s.push(c),
                }
            }
            Atom::Str(s)
        }
        '(' | '[' => {
            // A form to its matching close, nested forms and strings in it
            // included.
            let mut depth = 1usize;
            while depth > 0 {
                match chars.next() {
                    None => break,
                    Some('(' | '[') => depth += 1,
                    Some(')' | ']') => depth -= 1,
                    Some('"') => {
                        while let Some(c) = chars.next() {
                            match c {
                                '"' => break,
                                '\\' => {
                                    chars.next();
                                }
                                _ => {}
                            }
                        }
                    }
                    Some('\\') => {
                        chars.next();
                    }
                    Some(_) => {}
                }
            }
            Atom::Form
        }
        '\'' | '`' | ',' => {
            // A quoted form: the quote and the atom it quotes.
            next_atom(chars);
            Atom::Form
        }
        _ => {
            let mut s = String::new();
            let mut c = Some(c);
            while let Some(ch) = c {
                if ch == '\\' {
                    if let Some(n) = chars.next() {
                        s.push(n);
                    }
                } else {
                    s.push(ch);
                }
                c = match chars.peek() {
                    Some(&n)
                        if !(n.is_whitespace()
                            || matches!(n, '"' | '(' | ')' | '[' | ']' | ';' | '\'')) =>
                    {
                        chars.next()
                    }
                    _ => None,
                };
            }
            Atom::Sym(s)
        }
    })
}

/// A symbol Emacs's reader reads as a number, in the spelling
/// `number-to-string` gives it back: an integer without its sign's `+`,
/// leading zeros or a trailing point, a float in its shortest form with a
/// point (`1000.0`) and a two-digit exponent where it has one (`1e+21`).
fn number(text: &str) -> Option<String> {
    // A character: `?a` is its code.
    if let Some(rest) = text.strip_prefix('?') {
        let mut cs = rest.chars();
        if let (Some(c), None) = (cs.next(), cs.next())
            && c != '\\'
        {
            return Some(u32::from(c).to_string());
        }
    }
    let (sign, digits) = match text.as_bytes().first() {
        Some(b'+') => ("", &text[1..]),
        Some(b'-') => ("-", &text[1..]),
        _ => ("", text),
    };
    if digits.is_empty() {
        return None;
    }
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // An integer: digits, perhaps with a trailing point.
    let whole = digits.strip_suffix('.').unwrap_or(digits);
    if all_digits(whole) {
        let trimmed = whole.trim_start_matches('0');
        let n = if trimmed.is_empty() { "0" } else { trimmed };
        let sign = if n == "0" { "" } else { sign };
        return Some(format!("{sign}{n}"));
    }
    // A float: digits and a fraction, an exponent, or both.
    let (mantissa, exponent) = match digits.find(['e', 'E']) {
        Some(i) => (&digits[..i], Some(&digits[i + 1..])),
        None => (digits, None),
    };
    let (int, frac) = match mantissa.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (mantissa, None),
    };
    let int_ok = int.is_empty() || all_digits(int);
    let frac_ok = frac.is_none_or(all_digits);
    let exp_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        all_digits(e)
    });
    let has_digits = !int.is_empty() || frac.is_some_and(|f| !f.is_empty());
    if !(int_ok && frac_ok && exp_ok && has_digits) || (frac.is_none() && exponent.is_none()) {
        return None;
    }
    // A fraction with no digits after the point is not a float in Emacs.
    if frac == Some("") && exponent.is_none() {
        return None;
    }
    let parsed: f64 = format!("{sign}{mantissa}e{}", exponent.unwrap_or("0"))
        .parse()
        .ok()?;
    Some(emacs_float(parsed))
}

/// A float as Emacs's `number-to-string` spells it.
fn emacs_float(value: f64) -> String {
    let shortest = format!("{value:?}");
    match shortest.split_once('e') {
        Some((mantissa, exponent)) => {
            let (sign, digits) = match exponent.strip_prefix('-') {
                Some(digits) => ('-', digits),
                None => ('+', exponent),
            };
            format!("{mantissa}e{sign}{digits:0>2}")
        }
        None if shortest.contains(['.', 'i', 'N']) => shortest,
        None => format!("{shortest}.0"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_as_org_reads_them() {
        let read = AllowedValues::read("0:15 0:30 1:00");
        assert_eq!(read.values(), ["0:15", "0:30", "1:00"]);
        assert!(!read.others_allowed());
        let read = AllowedValues::read(r#"a "b c" "d\"e" f\ g ; a comment"#);
        assert_eq!(read.values(), ["a", "b c", "d\"e", "f g"]);
        // Numbers in Emacs's spelling; forms as Org gives them.
        let read = AllowedValues::read("007 +3 -0 2. 1e3 0.50 (a b) [c] 'q ?a");
        assert_eq!(
            read.values(),
            [
                "7", "3", "0", "2", "1000.0", "0.5", "???", "???", "???", "97"
            ]
        );
        // `:ETC` anywhere, as a symbol or a string.
        let read = AllowedValues::read(":ETC kitchen hall");
        assert_eq!(read.values(), ["kitchen", "hall"]);
        assert!(read.others_allowed());
        assert!(AllowedValues::read(r#"a ":ETC""#).others_allowed());
        assert_eq!(AllowedValues::read(""), AllowedValues::default());
        // A string left open runs to the end.
        assert_eq!(AllowedValues::read(r#"a "b c"#).values(), ["a", "b c"]);
    }

    #[test]
    fn a_written_value_reads_back_as_written() {
        let lists: [&[&str]; 4] = [
            &["kitchen", "hall"],
            &["In progress", "Done", "a\"b", "back\\slash"],
            &[
                "007", "1e3", "2.50", "12", "0", "-4", "(x)", "'q", ";", "?a", "#x", ".",
            ],
            &["", "x"],
        ];
        for values in lists {
            for others in [false, true] {
                let allowed = AllowedValues::new(values.iter().copied(), others);
                let written = allowed_values_value(&allowed).expect("writable");
                assert_eq!(AllowedValues::read(&written), allowed, "{written}");
            }
        }
        let written = allowed_values_value(&AllowedValues::new(["In progress", "12", "007"], true));
        assert_eq!(written.expect("writable"), r#""In progress" 12 "007" :ETC"#);
    }

    #[test]
    fn what_reads_as_something_else_is_refused() {
        for bad in ["a\nb", ":ETC"] {
            assert_eq!(
                allowed_values_value(&AllowedValues::new([bad], false)),
                Err(OperationError::InvalidPropertyValue(bad.to_owned()))
            );
        }
        assert!(allowed_values_value(&AllowedValues::new(Vec::<String>::new(), false)).is_err());
        assert_eq!(
            allowed_values_value(&AllowedValues::new(Vec::<String>::new(), true)).as_deref(),
            Ok(":ETC")
        );
    }
}
