//! Engine-agnostic FHIR® search value parsing and predicate helpers.
//!
//! Six database ports (`fhir-postgresql`, `fhir-sqlite`, `fhir-mysql`,
//! `fhir-mariadb`, `fhir-mssql`, `fhir-oracle`) used to carry six copies of
//! these functions outside `scripts/check-shared-core.sh`, which let calendar
//! validation and error-formatting fixes drift between ports. Everything here
//! is pure Rust with no SQL dialect assumptions; each port wraps the results in
//! its own placeholder syntax and `StoreError`.

/// Resolve a history `_since` with an explicit offset to the first stored
/// microsecond at or after the instant (P6.2h). Invalid instants return `None`.
#[must_use]
pub fn history_since(v: &str, format: UtcFormat) -> Option<String> {
    let b = v.as_bytes();
    let whole = b.len() >= 20 && matches!(b[10], b'T' | b't') && b[16] == b':';
    let time = v.get(19..).unwrap_or_default();
    let fraction = time.strip_prefix('.').unwrap_or_default();
    let finer = fraction.bytes().take_while(u8::is_ascii_digit).skip(6);
    let finer = finer.into_iter().any(|d| d != b'0');
    (whole && time.contains(['Z', 'z', '+', '-']))
        .then(|| date_range_utc(&v.to_ascii_uppercase(), format))
        .flatten()
        .and_then(|(from, next)| if finer { next } else { Some(from) })
}

/// How many of the newest `count` versions each table holds, given the time and
/// version of the newest in each (`(last_updated, version_id, table)`).
///
/// # Panics
/// Panics if a selected row names a table outside `0..tables`.
#[must_use]
pub fn history_shares(
    mut newest: Vec<(String, i64, usize)>,
    tables: usize,
    count: i64,
) -> Vec<i64> {
    newest.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    newest.truncate(usize::try_from(count).unwrap_or(usize::MAX));
    let mut shares = vec![0; tables];
    for (_, _, table) in newest {
        shares[table] += 1;
    }
    shares
}

/// One `_sort` key: parameter code (or `_id`/`_lastUpdated`) and direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortKey {
    pub code: String,
    pub descending: bool,
}

/// The comparison a page cursor (`after_id`) applies to `id` under `sort`
/// (`P6.3a`).
///
/// The cursor carries an id and nothing else, so it can only follow an
/// ordering by id: `>` with no sort or `_id` ascending, `<` with `_id`
/// descending.
///
/// # Errors
/// Returns the reason for every other sort: an id cursor would repeat some
/// rows and skip others.
///
/// ```
/// use fhir_store::search::{SortKey, cursor_comparison};
/// let by = |code: &str, descending| SortKey { code: code.into(), descending };
/// assert_eq!(cursor_comparison(&[]), Ok(">"));
/// assert_eq!(cursor_comparison(&[by("_id", true)]), Ok("<"));
/// assert!(cursor_comparison(&[by("birthdate", false)]).is_err());
/// ```
pub fn cursor_comparison(sort: &[SortKey]) -> Result<&'static str, String> {
    match sort {
        [] => Ok(">"),
        [key] if key.code == "_id" => Ok(if key.descending { "<" } else { ">" }),
        _ => Err(
            "a page cursor (after_id) follows _id order only; use no sort, _id or -_id, \
             or page this sort by offset"
                .to_string(),
        ),
    }
}

/// Split a search parameter value into its OR alternatives.
///
/// An unescaped comma separates alternatives; `\,` is a literal comma and
/// `\\` a literal backslash (FHIR search, "Escaping Search Parameters").
/// Any other backslash sequence (`\|`, `\$`) is left as written for the
/// caller that splits on that character.
///
/// ```
/// use fhir_store::search::split_or;
/// assert_eq!(split_or(r"a,b"), ["a", "b"]);
/// assert_eq!(split_or(r"Smith\, Jr"), ["Smith, Jr"]);
/// assert_eq!(split_or(r"a\\,b"), [r"a\", "b"]);
/// ```
#[must_use]
pub fn split_or(value: &str) -> Vec<String> {
    let mut alternatives = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            ',' => alternatives.push(std::mem::take(&mut current)),
            '\\' => match chars.next() {
                Some(escaped @ (',' | '\\')) => current.push(escaped),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            _ => current.push(c),
        }
    }
    alternatives.push(current);
    alternatives
}

/// As [`split_or`], but each alternative is left as written, escapes and all,
/// for a caller that goes on to split it (`system|code`). Follow with
/// [`unescape`] or [`split_pipes`].
///
/// ```
/// use fhir_store::search::split_or_escaped;
/// assert_eq!(split_or_escaped(r"a\,b,c\\"), [r"a\,b", r"c\\"]);
/// ```
#[must_use]
pub fn split_or_escaped(value: &str) -> Vec<&str> {
    split_unescaped(value, ',', usize::MAX)
}

/// Resolve FHIR® search escapes: `\,`, `\|`, `\$` and `\\` stand for the second
/// character. A backslash before anything else is literal.
///
/// ```
/// use fhir_store::search::unescape;
/// assert_eq!(unescape(r"a\|b\$c\\d\e"), r"a|b$c\d\e");
/// ```
#[must_use]
pub fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(escaped @ (',' | '|' | '$' | '\\')) => out.push(escaped),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Split one alternative at its unescaped `|` separators into at most `limit`
/// parts, each unescaped. The last part keeps any further separators.
///
/// ```
/// use fhir_store::search::split_pipes;
/// assert_eq!(split_pipes(r"http://s|a\|b", 2), ["http://s", "a|b"]);
/// assert_eq!(split_pipes(r"a\|b", 2), ["a|b"]);
/// assert_eq!(split_pipes(r"s\\|b|c", 2), [r"s\", "b|c"]);
/// ```
#[must_use]
pub fn split_pipes(value: &str, limit: usize) -> Vec<String> {
    split_unescaped(value, '|', limit)
        .into_iter()
        .map(unescape)
        .collect()
}

/// Split at each `separator` not preceded by an escaping backslash, into at
/// most `limit` parts.
fn split_unescaped(value: &str, separator: char, limit: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = value;
    let mut escaped = false;
    let mut from = 0;
    for (at, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == separator && limit > parts.len() && limit - parts.len() > 1 {
            parts.push(&value[from..at]);
            from = at + c.len_utf8();
            rest = &value[from..];
        }
    }
    parts.push(rest);
    parts
}

/// Split a date/dateTime search value into its FHIR comparison prefix and body.
#[must_use]
pub fn date_prefix(v: &str) -> (&str, &str) {
    match v.get(..2) {
        Some(p @ ("eq" | "ne" | "lt" | "gt" | "ge" | "le" | "sa" | "eb" | "ap")) => (p, &v[2..]),
        _ => ("eq", v),
    }
}

/// Split a number search value into its SQL comparison operator and numeric text.
///
/// A number that is not a finite decimal is refused without echoing the
/// submitted text (`RCA-IN-2`, `T11.7`): the database would otherwise cast it
/// to 0 (or fail obscurely) and answer a different question than the one asked.
///
/// # Errors
/// Returns a static diagnostic message if the numeric portion is not a finite
/// decimal number.
pub fn num_prefix(v: &str) -> Result<(&'static str, &str), &'static str> {
    let (op, num) = match v.get(..2) {
        Some("eq") => ("=", &v[2..]),
        Some("ne") => ("<>", &v[2..]),
        Some("lt") => ("<", &v[2..]),
        Some("gt") => (">", &v[2..]),
        Some("ge") => (">=", &v[2..]),
        Some("le") => ("<=", &v[2..]),
        // A stored number is one point, so "starts after" is above it and
        // "ends before" is below it. A `Range` has two, and both are asked
        // (`range_pred`).
        Some("sa") => (">", &v[2..]),
        Some("eb") => ("<", &v[2..]),
        _ => ("=", v),
    };
    match num.parse::<f64>() {
        Ok(n) if n.is_finite() => Ok((op, num)),
        _ => Err("invalid number value"),
    }
}

/// FHIR search precision: a number written `5.0` stands for the interval
/// `[4.95, 5.05)`, so an `eq` query matches `5.04` and an `ne` query excludes
/// it. Returns the decimal bounds as strings, computed with integer arithmetic
/// so no float rounding is involved; `None` for exponent notation or values too
/// long to hold, which keep exact comparison.
#[must_use]
pub fn precision_bounds(num: &str) -> Option<(String, String)> {
    let (neg, body) = match num.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, num.strip_prefix('+').unwrap_or(num)),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits_only = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits_only(int) || !digits_only(frac) {
        return None;
    }
    let digits = format!("{int}{frac}");
    if digits.len() > 30 {
        return None;
    }
    let n: i128 = digits.parse().ok()?;
    let n = if neg { -n } else { n };
    let scale = frac.len() + 1;
    let fmt = |m: i128| {
        let sign = if m < 0 { "-" } else { "" };
        let abs = format!("{:0>w$}", m.unsigned_abs(), w = scale + 1);
        let (i, f) = abs.split_at(abs.len() - scale);
        format!("{sign}{i}.{f}")
    };
    Some((fmt((2 * n - 1) * 5), fmt((2 * n + 1) * 5)))
}

/// Expand a finite decimal in scientific notation (e.g. `1e3` → `1000`,
/// `1.5e-2` → `0.015`) into plain fixed-point decimal form when it fits within
/// `DECIMAL(65, 30)` (at most 35 integer digits and 30 fractional digits).
///
/// MySQL and MariaDB truncate `CAST('1e3' AS DECIMAL(65,30))` to `1`; calling
/// this before binding avoids silent truncation while keeping exact decimal
/// arithmetic. Returns `None` if `num` has no exponent or exceeds the bounds.
#[must_use]
pub fn expand_scientific(num: &str) -> Option<String> {
    let (mantissa, exp_str) = num.split_once(['e', 'E'])?;
    let exp: i32 = exp_str.parse().ok()?;
    let (neg, body) = match mantissa.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits_only = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits_only(int) || !digits_only(frac) {
        return None;
    }
    let combined = format!("{int}{frac}");
    let trimmed = combined.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some("0".to_string());
    }
    let frac_len = i32::try_from(frac.len()).ok()?;
    let total_len = i32::try_from(trimmed.len()).ok()?;
    // Decimal point position relative to the start of `trimmed`:
    // `trimmed` represents `trimmed * 10^(exp - frac_len)`, so the decimal point
    // sits at `dot = total_len + exp - frac_len` digits from the left.
    let shift = exp.checked_sub(frac_len)?;
    let dot = total_len.checked_add(shift)?;
    if dot > 35 {
        return None;
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if dot >= total_len {
        let zeros = usize::try_from(dot.checked_sub(total_len)?).ok()?;
        out.push_str(trimmed);
        for _ in 0..zeros {
            out.push('0');
        }
    } else if dot > 0 {
        let split = usize::try_from(dot).ok()?;
        let frac_part = trimmed[split..].trim_end_matches('0');
        if frac_part.len() > 30 {
            return None;
        }
        out.push_str(&trimmed[..split]);
        if !frac_part.is_empty() {
            out.push('.');
            out.push_str(frac_part);
        }
    } else {
        let lead_zeros = usize::try_from(dot.checked_neg()?).ok()?;
        let frac_digits = trimmed.trim_end_matches('0');
        if lead_zeros.checked_add(frac_digits.len())? > 30 {
            return None;
        }
        out.push_str("0.");
        for _ in 0..lead_zeros {
            out.push('0');
        }
        out.push_str(frac_digits);
    }
    Some(out)
}

/// Build `lhs op num`, widening `eq`/`ne` to the FHIR precision interval.
/// `bind_rhs` pushes a numeric bound value and renders its SQL expression in
/// the caller's dialect.
pub fn numeric_pred(
    lhs: &str,
    op: &str,
    num: &str,
    mut bind_rhs: impl FnMut(&str) -> String,
) -> String {
    match (op, precision_bounds(num)) {
        ("=", Some((lo, hi))) => {
            let l = bind_rhs(&lo);
            let h = bind_rhs(&hi);
            format!("({lhs} >= {l} AND {lhs} < {h})")
        }
        ("<>", Some((lo, hi))) => {
            let l = bind_rhs(&lo);
            let h = bind_rhs(&hi);
            format!("({lhs} < {l} OR {lhs} >= {h})")
        }
        _ => format!("{lhs} {op} {}", bind_rhs(num)),
    }
}

/// The predicate of a quantity or number search on a `Range` (`P6.1`), made
/// from the predicate of one bound. `side(high, value)` compares the low bound,
/// or the high one, with `value` as a quantity; `low` and `high` are the bound
/// columns. `side` is called in the order its text appears in the result, so
/// that positional binds stay in step.
///
/// `eq` and `ap` need the searched value to cover both bounds. A missing bound
/// is open, so that `gt` matches a range with no high end. `sa` and `eb` ask
/// whether the whole range is above or below the value.
///
/// # Errors
/// Whatever `side` refuses.
pub fn range_pred<E>(
    value: &str,
    low: &str,
    high: &str,
    mut side: impl FnMut(bool, &str) -> Result<String, E>,
) -> Result<String, E> {
    let prefix = ["eq", "ne", "gt", "lt", "ge", "le", "sa", "eb", "ap"]
        .into_iter()
        .find(|p| value.starts_with(p))
        .unwrap_or("");
    let rest = &value[prefix.len()..];
    // The unit part of the value, which also applies to the side that is not
    // compared: `ge0` and `lt0` together hold for every number.
    let units = rest.find('|').map_or("", |at| &rest[at..]);
    Ok(match prefix {
        "ne" => {
            let exact = format!("eq{rest}");
            let low_eq = side(false, &exact)?;
            let high_eq = side(true, &exact)?;
            format!(
                "(({low} IS NOT NULL OR {high} IS NOT NULL) AND \
                 CASE WHEN {low_eq} AND {high_eq} THEN 0 ELSE 1 END = 1)"
            )
        }
        "gt" | "ge" => {
            let above = side(true, value)?;
            let below = side(false, &format!("ge0{units}"))?;
            let other = side(false, &format!("lt0{units}"))?;
            format!("({above} OR ({high} IS NULL AND ({below} OR {other})))")
        }
        "lt" | "le" => {
            let under = side(false, value)?;
            let above = side(true, &format!("ge0{units}"))?;
            let other = side(true, &format!("lt0{units}"))?;
            format!("({under} OR ({low} IS NULL AND ({above} OR {other})))")
        }
        "sa" => side(false, &format!("gt{rest}"))?,
        "eb" => side(true, &format!("lt{rest}"))?,
        _ => {
            let low_eq = side(false, value)?;
            let high_eq = side(true, value)?;
            format!("({low_eq} AND {high_eq})")
        }
    })
}

/// Parse `n` ASCII digits starting at `start` in `b`.
fn parse_digits(b: &[u8], start: usize, len: usize) -> Option<i64> {
    let slice = b.get(start..start + len)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(slice).ok()?.parse().ok()
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Validate the time-and-offset tail after `YYYY-MM-DDT`:
/// `HH:MM(:SS(.digits)?)?(Z|[+-]HH:MM)?`.
fn valid_time_tail(t: &str) -> bool {
    let b = t.as_bytes();
    let Some(hh) = parse_digits(b, 0, 2) else {
        return false;
    };
    if !(0..=23).contains(&hh) || b.get(2) != Some(&b':') {
        return false;
    }
    let Some(mm) = parse_digits(b, 3, 2) else {
        return false;
    };
    if !(0..=59).contains(&mm) {
        return false;
    }
    let mut pos = 5;
    if b.get(pos) == Some(&b':') {
        pos += 1;
        let Some(ss) = parse_digits(b, pos, 2) else {
            return false;
        };
        if !(0..=60).contains(&ss) {
            return false;
        }
        pos += 2;
        if b.get(pos) == Some(&b'.') {
            pos += 1;
            let frac_start = pos;
            while b.get(pos).is_some_and(u8::is_ascii_digit) {
                pos += 1;
            }
            if pos == frac_start {
                return false;
            }
        }
    }
    match b.get(pos) {
        None => true,
        Some(b'Z') => pos + 1 == b.len(),
        Some(b'+' | b'-') => {
            if pos + 6 != b.len() || b.get(pos + 3) != Some(&b':') {
                return false;
            }
            let Some(oh) = parse_digits(b, pos + 1, 2) else {
                return false;
            };
            let Some(om) = parse_digits(b, pos + 4, 2) else {
                return false;
            };
            (0..=23).contains(&oh) && (0..=59).contains(&om)
        }
        Some(_) => false,
    }
}

/// The exclusive end of the last year a FHIR date can name.
pub const YEAR_10000: &str = "10000-01-01T00:00:00Z";

/// `[start, end)` instants for a FHIR `date`/`dateTime` of any precision.
/// A `None` end means a full timestamp, whose end is `start` plus
/// [`date_step_micros`] (`P6.2e`).
///
/// The end of a range that runs to the end of 9999 is the true one,
/// [`YEAR_10000`], which PostgreSQL can bind and the other engines cannot:
/// they use [`date_range_utc`] or [`date_range_ymd`].
#[must_use]
pub fn date_bounds(v: &str) -> Option<(String, Option<String>)> {
    let b = v.as_bytes();
    let year = parse_digits(b, 0, 4)?;
    match b.len() {
        4 => Some((
            format!("{year:04}-01-01T00:00:00Z"),
            Some(if year >= 9999 {
                YEAR_10000.to_string()
            } else {
                format!("{:04}-01-01T00:00:00Z", year + 1)
            }),
        )),
        7 => {
            if b.get(4) != Some(&b'-') {
                return None;
            }
            let m = parse_digits(b, 5, 2)?;
            if !(1..=12).contains(&m) {
                return None;
            }
            let (ny, nm) = if m == 12 {
                (year + 1, 1)
            } else {
                (year, m + 1)
            };
            let end = if ny > 9999 {
                YEAR_10000.to_string()
            } else {
                format!("{ny:04}-{nm:02}-01T00:00:00Z")
            };
            Some((format!("{year:04}-{m:02}-01T00:00:00Z"), Some(end)))
        }
        10 => {
            if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
                return None;
            }
            let m = parse_digits(b, 5, 2)?;
            let d = parse_digits(b, 8, 2)?;
            let last = days_in(year, m);
            if last == 0 || !(1..=last).contains(&d) {
                return None;
            }
            let (ny, nm, nd) = if d < last {
                (year, m, d + 1)
            } else if m == 12 {
                (year + 1, 1, 1)
            } else {
                (year, m + 1, 1)
            };
            let end = if ny > 9999 {
                YEAR_10000.to_string()
            } else {
                format!("{ny:04}-{nm:02}-{nd:02}T00:00:00Z")
            };
            Some((format!("{year:04}-{m:02}-{d:02}T00:00:00Z"), Some(end)))
        }
        _ => {
            // Full dateTime: validate YYYY-MM-DDT<time> before passing to SQL
            // for [t, t + one unit of its precision).
            if b.len() < 16
                || b.get(4) != Some(&b'-')
                || b.get(7) != Some(&b'-')
                || b.get(10) != Some(&b'T')
            {
                return None;
            }
            let m = parse_digits(b, 5, 2)?;
            let d = parse_digits(b, 8, 2)?;
            let last = days_in(year, m);
            if last == 0 || !(1..=last).contains(&d) {
                return None;
            }
            if !valid_time_tail(&v[11..]) {
                return None;
            }
            Some((v.to_string(), None))
        }
    }
}

/// Output rendering format for UTC timestamps used by different SQL dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtcFormat {
    /// `YYYY-MM-DDTHH:MM:SS.ffffffZ` (ISO-8601 UTC with `T` and `Z`).
    IsoZ,
    /// `YYYY-MM-DDTHH:MM:SS.ffffff` (ISO-8601 UTC without `Z`, for MSSQL `DATETIME2(6)` / Oracle `TO_TIMESTAMP`).
    IsoNoZ,
    /// `YYYY-MM-DD HH:MM:SS.ffffff` (space-separated UTC, for SQLite `last_updated` / MySQL & MariaDB `DATETIME(6)`).
    Space,
}

/// Days since 1970-01-01 from a proleptic Gregorian `(y, m, d)`.
fn days_from_civil(y: i64, m: i64, d: i64) -> Option<i64> {
    let y = y.checked_sub(i64::from(m <= 2))?;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)
}

/// Inverse of [`days_from_civil`]: proleptic Gregorian `(y, m, d)` from days since 1970-01-01.
fn civil_from_days(days: i64) -> Option<(i64, i64, i64)> {
    let z = days.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.checked_add(era.checked_mul(400)?)?;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y.checked_add(i64::from(m <= 2))?;
    Some((y, m, d))
}

/// Parse a FHIR `dateTime` (`YYYY-MM-DDTHH:MM(:SS(.digits)?)?(Z|[+-]HH:MM)?`)
/// into UTC `(epoch_secs, micros, step_micros)`, where `step_micros` is one
/// unit of the precision written. Fraction digits past the sixth are dropped.
fn parse_fhir_datetime_utc(v: &str) -> Option<(i64, u32, u32)> {
    let b = v.as_bytes();
    if b.len() < 16
        || b.get(4) != Some(&b'-')
        || b.get(7) != Some(&b'-')
        || b.get(10) != Some(&b'T')
    {
        return None;
    }
    let y = parse_digits(b, 0, 4)?;
    let mo = parse_digits(b, 5, 2)?;
    let d = parse_digits(b, 8, 2)?;
    let last = days_in(y, mo);
    if last == 0 || !(1..=last).contains(&d) {
        return None;
    }
    let hh = parse_digits(b, 11, 2)?;
    if !(0..=23).contains(&hh) || b.get(13) != Some(&b':') {
        return None;
    }
    let mi = parse_digits(b, 14, 2)?;
    if !(0..=59).contains(&mi) {
        return None;
    }
    let mut pos = 16;
    let mut ss = 0_i64;
    let mut step_micros = 60_000_000_u32;
    let mut micros = 0_u32;
    if b.get(pos) == Some(&b':') {
        step_micros = 1_000_000;
        pos += 1;
        ss = parse_digits(b, pos, 2)?;
        if !(0..=60).contains(&ss) {
            return None;
        }
        pos += 2;
        if b.get(pos) == Some(&b'.') {
            pos += 1;
            let frac_start = pos;
            while b.get(pos).is_some_and(u8::is_ascii_digit) {
                pos += 1;
            }
            if pos == frac_start {
                return None;
            }
            let frac = &v[frac_start..pos];
            let mut acc = 0_u32;
            for i in 0..6 {
                let digit = frac.as_bytes().get(i).copied().unwrap_or(b'0') - b'0';
                acc = acc * 10 + u32::from(digit);
            }
            micros = acc;
            for _ in 0..frac.len().min(6) {
                step_micros /= 10;
            }
        }
    }
    let offset_secs: i64 = match b.get(pos) {
        None => 0,
        Some(b'Z') if pos + 1 == b.len() => 0,
        Some(sign_b @ (b'+' | b'-')) => {
            if pos + 6 != b.len() || b.get(pos + 3) != Some(&b':') {
                return None;
            }
            let oh = parse_digits(b, pos + 1, 2)?;
            let om = parse_digits(b, pos + 4, 2)?;
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
                return None;
            }
            let mag = oh * 3600 + om * 60;
            if *sign_b == b'+' { mag } else { -mag }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo, d)?;
    let local_secs = days
        .checked_mul(86_400)?
        .checked_add(hh * 3600 + mi * 60 + ss)?;
    let utc_secs = local_secs.checked_sub(offset_secs)?;
    Some((utc_secs, micros, step_micros))
}

fn format_utc_secs(secs: i64, micros: u32, fmt: UtcFormat) -> Option<String> {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days)?;
    if !(0..=9999).contains(&y) {
        return None;
    }
    let hh = sod / 3600;
    let mi = (sod % 3600) / 60;
    let ss = sod % 60;
    Some(match fmt {
        UtcFormat::IsoZ => format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mi:02}:{ss:02}.{micros:06}Z"),
        UtcFormat::IsoNoZ => format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mi:02}:{ss:02}.{micros:06}"),
        UtcFormat::Space => format!("{y:04}-{mo:02}-{d:02} {hh:02}:{mi:02}:{ss:02}.{micros:06}"),
    })
}

/// Normalize a FHIR `dateTime` (with optional `Z` or `±HH:MM` offset) to a
/// fixed-width UTC string in `fmt`, preserving chronological sort order.
#[must_use]
pub fn normalize_fhir_ts(v: &str, fmt: UtcFormat) -> Option<String> {
    let (secs, micros, _) = parse_fhir_datetime_utc(v)?;
    format_utc_secs(secs, micros, fmt)
}

/// Microseconds in one unit of the precision a full `dateTime` was written to
/// (`P6.2e`): a minute, a second, or `10^-n` seconds for `n` fraction digits.
/// Storage holds microseconds, so six or more digits give 1.
///
/// ```
/// use fhir_store::search::date_step_micros;
/// assert_eq!(date_step_micros("2026-12-03T12:00:00.123Z"), Some(1_000));
/// assert_eq!(date_step_micros("2026-12-03T12:00:00Z"), Some(1_000_000));
/// assert_eq!(date_step_micros("2026-12-03"), None);
/// ```
#[must_use]
pub fn date_step_micros(v: &str) -> Option<u32> {
    parse_fhir_datetime_utc(v).map(|(_, _, step)| step)
}

/// Compute exact `[lo, hi)` UTC strings for any FHIR `date`/`dateTime` search
/// value, computing the exclusive upper bound in pure Rust so engines do not
/// disagree on `datetime()` / `DATEADD` / `TO_TIMESTAMP` formatting.
///
/// The end is `None` when the range runs to the end of 9999: no engine's
/// timestamp type holds the instant after it, so the range has no upper bound
/// and [`endless_range_pred`] writes the comparison.
///
/// ```
/// use fhir_store::search::{UtcFormat, date_range_utc};
/// let (lo, hi) = date_range_utc("9999-12-31", UtcFormat::IsoZ).unwrap();
/// assert_eq!(lo, "9999-12-31T00:00:00.000000Z");
/// assert_eq!(hi, None);
/// ```
#[must_use]
pub fn date_range_utc(v: &str, fmt: UtcFormat) -> Option<(String, Option<String>)> {
    let (lo, hi) = date_bounds(v)?;
    if let Some(h) = hi {
        let lo_s = normalize_fhir_ts(&lo, fmt)?;
        if h == YEAR_10000 {
            return Some((lo_s, None));
        }
        return Some((lo_s, Some(normalize_fhir_ts(&h, fmt)?)));
    }
    let (secs, micros, step) = parse_fhir_datetime_utc(&lo)?;
    let lo_s = format_utc_secs(secs, micros, fmt)?;
    let end = secs
        .checked_mul(1_000_000)?
        .checked_add(i64::from(micros))?
        .checked_add(i64::from(step))?;
    let end_micros = u32::try_from(end.rem_euclid(1_000_000)).ok()?;
    // The start is in 9999 or before, so an end that does not format is past it.
    let hi_s = format_utc_secs(end.div_euclid(1_000_000), end_micros, fmt);
    Some((lo_s, hi_s))
}

/// Compute exact `[lo, hi)` 10-character `YYYY-MM-DD` date strings for searching
/// a `ColTy::Date` column stored as `YYYY-MM-DD` text. The end is `None` as in
/// [`date_range_utc`].
#[must_use]
pub fn date_range_ymd(v: &str) -> Option<(String, Option<String>)> {
    let ymd = |day: i64| -> Option<String> {
        let (y, m, d) = civil_from_days(day)?;
        Some(format!("{y:04}-{m:02}-{d:02}"))
    };
    let (lo, hi) = date_bounds(v)?;
    if let Some(h) = hi {
        let hi_s = if h == YEAR_10000 {
            None
        } else {
            Some(h.get(..10)?.to_string())
        };
        return Some((lo.get(..10)?.to_string(), hi_s));
    }
    let (secs, _, _) = parse_fhir_datetime_utc(&lo)?;
    let day = secs.div_euclid(86_400);
    // An offset can carry the instant itself out of the years a column holds.
    let (year, _, _) = civil_from_days(day)?;
    if !(0..=9999).contains(&year) {
        return None;
    }
    let next = day.checked_add(1)?;
    let hi_s = if civil_from_days(next)?.0 > 9999 {
        None
    } else {
        Some(ymd(next)?)
    };
    Some((ymd(day)?, hi_s))
}

/// The predicate for a date search whose range has no end, that is, one that
/// runs to the end of 9999 ([`date_range_utc`]). `None` for `lt`, `ge` and
/// `eb`, which compare with the start only: write those as for any range.
///
/// `start` is the sort column of a point value or of a Period's start, and
/// `end` the sort column of a Period's end. `from_lo` is the caller's SQL for
/// "at or after the range's start": for a Period, what `ge` compiles to; for a
/// point value, `{start} >= <bound start>`. It is called at most once, and only
/// when its SQL is used, so it may bind.
///
/// ```
/// use fhir_store::search::endless_range_pred;
/// let sql = |prefix| endless_range_pred(prefix, "d", None, || "d >= ?".to_string());
/// assert_eq!(sql("eq").as_deref(), Some("(d >= ?)"));
/// assert_eq!(sql("gt").as_deref(), Some("1 = 0"));
/// assert_eq!(sql("ge"), None);
/// ```
#[must_use]
pub fn endless_range_pred(
    prefix: &str,
    start: &str,
    end: Option<&str>,
    from_lo: impl FnOnce() -> String,
) -> Option<String> {
    // A Period with neither bound is absent, and matches nothing.
    let present = match end {
        Some(e) => format!("({start} IS NOT NULL OR {e} IS NOT NULL)"),
        None => format!("{start} IS NOT NULL"),
    };
    Some(match prefix {
        "eq" => format!("({})", from_lo()),
        "ne" => format!("({present} AND NOT ({}))", from_lo()),
        // Everything starts before the end of time.
        "le" => present,
        // Only an open end reaches past it.
        "gt" => match end {
            Some(e) => format!("({e} IS NULL AND {start} IS NOT NULL)"),
            None => "1 = 0".to_string(),
        },
        "sa" => "1 = 0".to_string(),
        _ => return None,
    })
}

/// [`date_range_utc`] with the missing end replaced by the last microsecond of
/// 9999, which an exclusive comparison then loses.
#[deprecated(note = "use date_range_utc, which loses no instant of 9999-12-31")]
#[must_use]
pub fn date_bounds_utc(v: &str, fmt: UtcFormat) -> Option<(String, String)> {
    let (lo, hi) = date_range_utc(v, fmt)?;
    let hi = match hi {
        Some(hi) => hi,
        None => normalize_fhir_ts("9999-12-31T23:59:59.999999Z", fmt)?,
    };
    Some((lo, hi))
}

/// [`date_range_ymd`] with the missing end replaced by a text that sorts after
/// every date, so that it holds only where dates are compared as text.
#[deprecated(note = "use date_range_ymd, which says when a range has no end")]
#[must_use]
pub fn date_bounds_ymd(v: &str) -> Option<(String, String)> {
    let (lo, hi) = date_range_ymd(v)?;
    let hi = match hi {
        Some(hi) => hi,
        None => "9999-12-32".to_string(),
    };
    Some((lo, hi))
}

/// Escape `%`, `_`, and `\` for a SQL `LIKE ... ESCAPE '\'` pattern.
#[must_use]
pub fn like_escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// How a FHIR `reference` search parameter should be matched in SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceMatch<'a> {
    /// No row can match (e.g., type restriction or type modifier conflicts
    /// with the reference value's type). Emit `1 = 0`.
    Never,
    /// Match the stored external URL or fragment (`url_col = url`).
    Url(&'a str),
    /// Match both target type and logical id (`type_col = ty AND id_col = id`).
    Typed { ty: &'a str, id: &'a str },
    /// Bare id with parameter-level target type restrictions (`type_col IN (...) AND id_col = id`).
    IdInTypes { id: &'a str },
    /// Bare id with no type restriction (`id_col = id`).
    BareId(&'a str),
}

/// Validate a reference search modifier and classify how `value` should be
/// matched against `allowed_types`.
///
/// Only FHIR resource-type modifiers (starting with an ASCII uppercase letter,
/// e.g. `:Patient`) are supported on reference targets. Any other modifier
/// (`:not`, `:missing`, `:identifier`, `:above`, `:below`, …) is explicitly
/// refused rather than silently ignored — ignoring `:not` would return the
/// exact opposite clinical set.
///
/// # Errors
/// Returns an error message when an unsupported modifier is supplied or when a
/// type modifier is combined with a URL/fragment reference.
pub fn classify_reference<'a>(
    modifier: Option<&'a str>,
    value: &'a str,
    allowed_types: &[String],
) -> Result<ReferenceMatch<'a>, String> {
    let tymod = match modifier {
        None => None,
        Some(m)
            if m.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && m.bytes().all(|c| c.is_ascii_alphanumeric()) =>
        {
            Some(m)
        }
        Some(m) => {
            return Err(format!("unsupported search modifier :{m}"));
        }
    };

    if value.contains("://") || value.starts_with("urn:") || value.starts_with('#') {
        if let Some(tm) = tymod {
            return Err(format!(
                "type modifier :{tm} cannot be combined with a URL or fragment reference"
            ));
        }
        return Ok(ReferenceMatch::Url(value));
    }

    if let Some((ty, id)) = value.split_once('/') {
        if let Some(tm) = tymod
            && tm != ty
        {
            return Ok(ReferenceMatch::Never);
        }
        if !allowed_types.is_empty() && !allowed_types.iter().any(|t| t == ty) {
            return Ok(ReferenceMatch::Never);
        }
        // More than `Type/id`, as in `Patient/p1/_history/2`, is stored whole,
        // like an address, and matched whole.
        if id.contains('/') {
            return Ok(ReferenceMatch::Url(value));
        }
        return Ok(ReferenceMatch::Typed { ty, id });
    }

    match tymod {
        Some(ty) => {
            if !allowed_types.is_empty() && !allowed_types.iter().any(|t| t == ty) {
                return Ok(ReferenceMatch::Never);
            }
            Ok(ReferenceMatch::Typed { ty, id: value })
        }
        // Bare id: keep the parameter's target type restriction, or
        // `patient=x` would also match `Group/x`.
        None if !allowed_types.is_empty() => Ok(ReferenceMatch::IdInTypes { id: value }),
        None => Ok(ReferenceMatch::BareId(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_cutoff_rounds_only_a_nonzero_remainder() {
        assert_eq!(
            history_since("2026-12-31T23:59:59.9999991Z", UtcFormat::Space).as_deref(),
            Some("2027-01-01 00:00:00.000000")
        );
        assert_eq!(
            history_since("2026-12-31T23:59:59.1234560+01:00", UtcFormat::IsoNoZ).as_deref(),
            Some("2026-12-31T22:59:59.123456")
        );
        assert_eq!(history_since("2026-12-31T23:59:59", UtcFormat::Space), None);
    }

    /// A version-specific reference is stored whole, so it is matched whole.
    #[test]
    fn a_version_specific_reference_is_matched_as_written() {
        let value = "Patient/p1/_history/2";
        assert_eq!(
            classify_reference(None, value, &[]),
            Ok(ReferenceMatch::Url(value))
        );
        assert_eq!(
            classify_reference(Some("Patient"), value, &["Patient".into()]),
            Ok(ReferenceMatch::Url(value))
        );
        assert_eq!(
            classify_reference(Some("Group"), value, &[]),
            Ok(ReferenceMatch::Never)
        );
        assert_eq!(
            classify_reference(None, value, &["Group".into()]),
            Ok(ReferenceMatch::Never)
        );
    }

    #[test]
    fn history_page_orders_by_time_then_version_across_tables() {
        let rows = vec![("b".into(), 1, 0), ("a".into(), 7, 1), ("b".into(), 2, 2)];
        assert_eq!(history_shares(rows.clone(), 3, 1), [0, 0, 1]);
        assert_eq!(history_shares(rows, 3, 2), [1, 0, 1]);
    }

    #[test]
    fn split_or_honours_escaped_commas_and_keeps_other_escapes() {
        assert_eq!(split_or(""), [""]);
        assert_eq!(split_or(",b,"), ["", "b", ""]);
        assert_eq!(split_or(r"a\,b,c"), ["a,b", "c"]);
        assert_eq!(split_or(r"x\|y"), [r"x\|y"], "left for the token split");
        assert_eq!(split_or(r"x\"), [r"x\"], "a trailing backslash is literal");
    }

    #[test]
    fn a_page_cursor_follows_only_an_id_order() {
        let by = |code: &str, descending| SortKey {
            code: code.into(),
            descending,
        };
        assert_eq!(cursor_comparison(&[]), Ok(">"));
        assert_eq!(cursor_comparison(&[by("_id", false)]), Ok(">"));
        assert_eq!(cursor_comparison(&[by("_id", true)]), Ok("<"));
        // A second key, or another first one, would repeat and skip rows (P6.3a).
        for sort in [
            vec![by("birthdate", false)],
            vec![by("_lastUpdated", true)],
            vec![by("_id", false), by("birthdate", false)],
        ] {
            let e = cursor_comparison(&sort).expect_err("not an id order");
            assert!(e.contains("after_id") && e.contains("offset"), "{e}");
        }
    }

    #[test]
    fn escaped_separators_do_not_split_and_are_resolved_once() {
        assert_eq!(split_or_escaped(r"a\,b,c\\"), [r"a\,b", r"c\\"]);
        assert_eq!(split_or_escaped(""), [""]);
        assert_eq!(split_pipes(r"http://s|a\|b", 2), ["http://s", "a|b"]);
        assert_eq!(split_pipes(r"s\\|b|c", 2), [r"s\", "b|c"]);
        assert_eq!(split_pipes("a|b|c", 3), ["a", "b", "c"]);
        // A limit of 0 or 1 never splits; the value is still unescaped.
        for limit in [0, 1] {
            assert_eq!(split_pipes(r"a|b\|c", limit), ["a|b|c"], "{limit}");
        }
        // The separator may follow a character of several bytes.
        assert_eq!(split_pipes("é|ü", 2), ["é", "ü"]);
    }

    #[test]
    fn unescape_resolves_the_four_search_escapes_only() {
        assert_eq!(unescape(r"a\,b\|c\$d\\e"), r"a,b|c$d\e");
        assert_eq!(unescape(r"\d\e"), r"\d\e", "not a search escape");
        assert_eq!(unescape(r"\\,"), r"\,", "each backslash is read once");
        assert_eq!(unescape(r"x\"), r"x\", "a trailing backslash is literal");
    }

    #[test]
    fn a_date_step_is_one_unit_of_the_written_precision() {
        for (written, step) in [
            ("2026-12-03T12:00Z", Some(60_000_000)),
            ("2026-12-03T12:00:00Z", Some(1_000_000)),
            ("2026-12-03T12:00:00.1Z", Some(100_000)),
            ("2026-12-03T12:00:00.123+02:00", Some(1_000)),
            ("2026-12-03T12:00:00.123456Z", Some(1)),
            ("2026-12-03", None),
            ("noon", None),
        ] {
            assert_eq!(date_step_micros(written), step, "{written}");
        }
    }

    #[test]
    fn year_9999_is_searchable_not_refused() {
        let end = Some(YEAR_10000.to_string());
        for v in ["9999", "9999-12", "9999-12-31"] {
            assert_eq!(date_bounds(v).map(|b| b.1), Some(end.clone()), "{v}");
            // F-211: no instant of the last day is outside the range.
            assert_eq!(date_range_utc(v, UtcFormat::IsoZ).map(|b| b.1), Some(None));
            assert_eq!(date_range_ymd(v).map(|b| b.1), Some(None), "{v}");
        }
        assert_eq!(
            date_range_ymd("9999-12-31T12:00:00Z"),
            Some(("9999-12-31".into(), None))
        );
        // The day before has an end.
        assert_eq!(
            date_range_ymd("9999-12-30"),
            Some(("9999-12-30".into(), Some("9999-12-31".into())))
        );
        // An offset that carries the instant past 9999 is refused.
        assert_eq!(date_range_ymd("9999-12-31T23:00:00-02:00"), None);
        assert_eq!(
            date_range_utc("9999-12-31T23:00:00-02:00", UtcFormat::IsoZ),
            None
        );
    }

    #[test]
    fn an_endless_range_compares_with_its_start_only() {
        let point = |p| endless_range_pred(p, "s", None, || "s >= ?".into());
        let period = |p| endless_range_pred(p, "s", Some("e"), || "GE".into());
        assert_eq!(point("eq").as_deref(), Some("(s >= ?)"));
        assert_eq!(
            point("ne").as_deref(),
            Some("(s IS NOT NULL AND NOT (s >= ?))")
        );
        assert_eq!(point("le").as_deref(), Some("s IS NOT NULL"));
        assert_eq!(point("gt").as_deref(), Some("1 = 0"));
        assert_eq!(point("sa").as_deref(), Some("1 = 0"));
        let present = "(s IS NOT NULL OR e IS NOT NULL)";
        assert_eq!(period("eq").as_deref(), Some("(GE)"));
        assert_eq!(period("ne"), Some(format!("({present} AND NOT (GE))")));
        assert_eq!(period("le").as_deref(), Some(present));
        assert_eq!(
            period("gt").as_deref(),
            Some("(e IS NULL AND s IS NOT NULL)")
        );
        assert_eq!(period("sa").as_deref(), Some("1 = 0"));
        // These compare with the start only, so they are the caller's own.
        for p in ["lt", "ge", "eb"] {
            assert_eq!(point(p), None);
            assert_eq!(period(p), None);
        }
    }

    /// A `Range` predicate asks the caller for each bound it compares, in the
    /// order the text appears, so that positional binds stay in step (P6.1b).
    #[test]
    fn a_range_predicate_compares_the_bounds_its_prefix_needs() {
        let run = |value: &str| {
            let mut asked = Vec::new();
            let sql = range_pred(value, "lo", "hi", |high, v| {
                asked.push((high, v.to_string()));
                Ok::<_, ()>(format!("#{}", asked.len()))
            })
            .expect("no side refuses");
            (sql, asked)
        };
        let (lo, hi) = (false, true);
        let sides = |list: &[(bool, &str)]| -> Vec<(bool, String)> {
            list.iter().map(|(h, v)| (*h, (*v).to_string())).collect()
        };

        for value in ["5|u", "eq5|u", "ap5|u"] {
            let (sql, asked) = run(value);
            assert_eq!(sql, "(#1 AND #2)", "{value}");
            assert_eq!(asked, sides(&[(lo, value), (hi, value)]));
        }

        let (sql, asked) = run("ne5|u");
        assert_eq!(
            sql,
            "((lo IS NOT NULL OR hi IS NOT NULL) AND CASE WHEN #1 AND #2 THEN 0 ELSE 1 END = 1)"
        );
        assert_eq!(asked, sides(&[(lo, "eq5|u"), (hi, "eq5|u")]));

        // A missing high end is open, and the unit still has to match.
        for value in ["gt5|u", "ge5|u"] {
            let (sql, asked) = run(value);
            assert_eq!(sql, "(#1 OR (hi IS NULL AND (#2 OR #3)))", "{value}");
            assert_eq!(asked, sides(&[(hi, value), (lo, "ge0|u"), (lo, "lt0|u")]));
        }
        for value in ["lt5|u", "le5|u"] {
            let (sql, asked) = run(value);
            assert_eq!(sql, "(#1 OR (lo IS NULL AND (#2 OR #3)))", "{value}");
            assert_eq!(asked, sides(&[(lo, value), (hi, "ge0|u"), (hi, "lt0|u")]));
        }

        assert_eq!(run("sa5"), ("#1".into(), sides(&[(lo, "gt5")])));
        assert_eq!(run("eb5"), ("#1".into(), sides(&[(hi, "lt5")])));
    }

    #[test]
    fn a_range_predicate_passes_on_a_refusal() {
        for value in ["5", "ne5", "gt5", "lt5", "sa5", "eb5"] {
            let refused = range_pred(value, "lo", "hi", |_, _| Err::<String, _>("no"));
            assert_eq!(refused, Err("no"), "{value}");
        }
    }

    /// An unused bind shifts every later placeholder on the same query (P6.2e).
    #[test]
    fn an_endless_range_binds_only_the_values_in_its_sql() {
        for end in [None, Some("e")] {
            for prefix in ["eq", "ne", "lt", "ge", "eb", "le", "gt", "sa"] {
                let mut values = Vec::new();
                let sql = endless_range_pred(prefix, "s", end, || {
                    values.push("9999-01-01");
                    "s >= ?".into()
                })
                .unwrap_or_default();
                let expected = usize::from(matches!(prefix, "eq" | "ne"));
                assert_eq!(values.len(), expected, "{prefix} {end:?}");
                assert_eq!(sql.matches('?').count(), values.len(), "{sql}");
            }
        }
    }

    /// The old signatures still answer for a caller built against them.
    #[test]
    #[allow(deprecated)]
    fn the_deprecated_bounds_end_as_late_as_their_type_allows() {
        assert_eq!(
            date_bounds_utc("9999-12-31", UtcFormat::Space),
            Some((
                "9999-12-31 00:00:00.000000".into(),
                "9999-12-31 23:59:59.999999".into()
            ))
        );
        let (lo, hi) = date_bounds_ymd("9999-12-31").expect("a date");
        assert!(lo.as_str() <= "9999-12-31" && "9999-12-31" < hi.as_str());
        assert_eq!(
            date_bounds_utc("2024-06-15", UtcFormat::Space),
            Some((
                "2024-06-15 00:00:00.000000".into(),
                "2024-06-16 00:00:00.000000".into()
            ))
        );
        assert_eq!(
            date_bounds_ymd("2024"),
            Some(("2024-01-01".into(), "2025-01-01".into()))
        );
    }

    /// P6.2e: the exclusive upper bound follows the precision written.
    #[test]
    fn a_timestamp_upper_bound_follows_its_precision() {
        for (value, lo, hi) in [
            (
                "2026-12-03T12:00:00.123Z",
                "2026-12-03T12:00:00.123000Z",
                "2026-12-03T12:00:00.124000Z",
            ),
            (
                "2026-12-03T12:00:00.1Z",
                "2026-12-03T12:00:00.100000Z",
                "2026-12-03T12:00:00.200000Z",
            ),
            (
                "2026-12-31T23:59:59.999Z",
                "2026-12-31T23:59:59.999000Z",
                "2027-01-01T00:00:00.000000Z",
            ),
            (
                "2026-12-03T12:00:00.123456Z",
                "2026-12-03T12:00:00.123456Z",
                "2026-12-03T12:00:00.123457Z",
            ),
            (
                "2026-12-03T12:00:00.123456789Z",
                "2026-12-03T12:00:00.123456Z",
                "2026-12-03T12:00:00.123457Z",
            ),
            (
                "2026-12-03T12:00:00Z",
                "2026-12-03T12:00:00.000000Z",
                "2026-12-03T12:00:01.000000Z",
            ),
            (
                "2026-12-03T12:00Z",
                "2026-12-03T12:00:00.000000Z",
                "2026-12-03T12:01:00.000000Z",
            ),
        ] {
            assert_eq!(
                date_range_utc(value, UtcFormat::IsoZ),
                Some((lo.to_string(), Some(hi.to_string()))),
                "{value}"
            );
        }
        // No year 10000: the last second has no end to compare with.
        assert_eq!(
            date_range_utc("9999-12-31T23:59:59Z", UtcFormat::IsoZ),
            Some(("9999-12-31T23:59:59.000000Z".into(), None))
        );
    }

    #[test]
    fn date_bounds_validates_calendar_and_rejects_malformed() {
        assert_eq!(
            date_bounds("2024"),
            Some((
                "2024-01-01T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-12"),
            Some((
                "2024-12-01T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-02-28"),
            Some((
                "2024-02-28T00:00:00Z".into(),
                Some("2024-02-29T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2023-02-28"),
            Some((
                "2023-02-28T00:00:00Z".into(),
                Some("2023-03-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-01-02T03:04:05Z"),
            Some(("2024-01-02T03:04:05Z".into(), None))
        );
        assert_eq!(
            date_bounds("2024-01-02T03:04:05.123+02:00"),
            Some(("2024-01-02T03:04:05.123+02:00".into(), None))
        );

        // Malformed inputs must be rejected before reaching SQL.
        for bad in [
            "bad",
            "-001",
            "+123",
            "2026X99",
            "2024/04",
            "2024-13",
            "2024/04/30",
            "2024-13-01",
            "2024-02-30",
            "2023-02-29",
            "2024-01-02 03:04:05Z",
            "2026Tgarbage",
            "2024-01-02T25:00:00Z",
            "2024-01-02T03:60:00Z",
            "2024-01-02T03:04:05.",
            "2024-01-02T03:04:05+99:00",
        ] {
            assert_eq!(date_bounds(bad), None, "must reject {bad:?}");
        }
    }

    #[test]
    fn num_prefix_rejects_non_finite_without_echoing_input() {
        assert_eq!(num_prefix("gt5.0"), Ok((">", "5.0")));
        assert_eq!(num_prefix("sa5"), Ok((">", "5")));
        assert_eq!(num_prefix("eb5"), Ok(("<", "5")));
        assert_eq!(num_prefix("42"), Ok(("=", "42")));
        let err = num_prefix("not-a-number-phi").unwrap_err();
        assert_eq!(err, "invalid number value");
        assert!(!err.contains("phi"));
        assert!(num_prefix("NaN").is_err());
        assert!(num_prefix("inf").is_err());
    }

    #[test]
    fn classify_reference_refuses_unsupported_modifiers_and_checks_type_conflicts() {
        let patient_only = vec!["Patient".to_string()];
        let any: Vec<String> = Vec::new();

        // Lowercase modifiers like :not / :missing / :identifier must be refused, never ignored.
        for m in ["not", "missing", "identifier", "above", "below", ""] {
            assert!(
                classify_reference(Some(m), "Patient/123", &any).is_err(),
                ":{m} must be refused on Type/id"
            );
            assert!(
                classify_reference(Some(m), "123", &any).is_err(),
                ":{m} must be refused on bare id"
            );
            assert!(
                classify_reference(Some(m), "https://example.org/Patient/123", &any).is_err(),
                ":{m} must be refused on URL"
            );
        }

        // Conflicting type modifier on Type/id cannot match anything.
        assert_eq!(
            classify_reference(Some("Patient"), "Observation/123", &any),
            Ok(ReferenceMatch::Never)
        );
        assert_eq!(
            classify_reference(Some("Patient"), "Patient/123", &any),
            Ok(ReferenceMatch::Typed {
                ty: "Patient",
                id: "123"
            })
        );
        // Type modifier on URL is refused rather than silently ignored.
        assert!(
            classify_reference(Some("Patient"), "https://example.org/Patient/123", &any).is_err()
        );
        // Type restriction on bare id is preserved.
        assert_eq!(
            classify_reference(None, "123", &patient_only),
            Ok(ReferenceMatch::IdInTypes { id: "123" })
        );
        assert_eq!(
            classify_reference(Some("Group"), "123", &patient_only),
            Ok(ReferenceMatch::Never)
        );
    }

    #[test]
    fn precision_and_like_escape_work() {
        assert_eq!(
            precision_bounds("5.0"),
            Some(("4.95".into(), "5.05".into()))
        );
        assert_eq!(like_escape(r"a%b_c\d"), r"a\%b\_c\\d");
        assert_eq!(expand_scientific("1e3").as_deref(), Some("1000"));
        assert_eq!(expand_scientific("1.5e-2").as_deref(), Some("0.015"));
        assert_eq!(expand_scientific("-2.5E+4").as_deref(), Some("-25000"));
        assert_eq!(expand_scientific("1.234e2").as_deref(), Some("123.4"));
        assert_eq!(expand_scientific("0e50").as_deref(), Some("0"));
        assert_eq!(expand_scientific("1e40"), None);
        assert_eq!(expand_scientific("5.0"), None);
    }

    #[test]
    fn utc_normalization_and_bounds_handle_offsets_and_rollovers() {
        assert_eq!(
            normalize_fhir_ts("2024-06-15T01:00:00+02:00", UtcFormat::IsoZ).as_deref(),
            Some("2024-06-14T23:00:00.000000Z")
        );
        assert_eq!(
            normalize_fhir_ts("2024-06-15T23:30:00.5-02:00", UtcFormat::IsoNoZ).as_deref(),
            Some("2024-06-16T01:30:00.500000")
        );
        assert_eq!(
            normalize_fhir_ts("2024-06-15T10:30:00Z", UtcFormat::Space).as_deref(),
            Some("2024-06-15 10:30:00.000000")
        );
        // Full timestamp rolls over year boundary cleanly on +1 second.
        assert_eq!(
            date_range_utc("2024-12-31T23:59:59Z", UtcFormat::IsoNoZ),
            Some((
                "2024-12-31T23:59:59.000000".into(),
                Some("2025-01-01T00:00:00.000000".into()),
            ))
        );
        // ColTy::Date YMD bounds.
        assert_eq!(
            date_range_ymd("2024-06-15"),
            Some(("2024-06-15".into(), Some("2024-06-16".into())))
        );
        assert_eq!(
            date_range_ymd("2024"),
            Some(("2024-01-01".into(), Some("2025-01-01".into())))
        );
        assert_eq!(date_range_ymd("2024-02-30"), None);
    }

    #[test]
    fn exhaustive_prefix_numeric_date_and_reference_branches() {
        // Every date_prefix branch including default "eq".
        for (raw, want_p, want_b) in [
            ("eq2024", "eq", "2024"),
            ("ne2024", "ne", "2024"),
            ("lt2024", "lt", "2024"),
            ("gt2024", "gt", "2024"),
            ("ge2024", "ge", "2024"),
            ("le2024", "le", "2024"),
            ("sa2024", "sa", "2024"),
            ("eb2024", "eb", "2024"),
            ("ap2024", "ap", "2024"),
            ("2024", "eq", "2024"),
        ] {
            assert_eq!(date_prefix(raw), (want_p, want_b));
        }

        // Every num_prefix operator branch.
        for (raw, op, num) in [
            ("eq1", "=", "1"),
            ("ne2", "<>", "2"),
            ("lt3", "<", "3"),
            ("gt4", ">", "4"),
            ("ge5", ">=", "5"),
            ("le6", "<=", "6"),
            ("7", "=", "7"),
        ] {
            assert_eq!(num_prefix(raw), Ok((op, num)));
        }

        // precision_bounds edges: negative, malformed, >30 digits.
        assert_eq!(
            precision_bounds("-5.0"),
            Some(("-5.05".into(), "-4.95".into()))
        );
        assert_eq!(precision_bounds("."), None);
        assert_eq!(precision_bounds("12a"), None);
        assert_eq!(precision_bounds(&"1".repeat(31)), None);

        // expand_scientific edges: bad mantissa, >30 frac digits, dot > 0 with >30 frac digits.
        assert_eq!(expand_scientific("1.2.3e2"), None);
        assert_eq!(expand_scientific(".e2"), None);
        assert_eq!(expand_scientific("1.2e-30"), None);
        assert_eq!(expand_scientific(&format!("1.{}e1", "2".repeat(32))), None);
        assert_eq!(expand_scientific("12.0e-1").as_deref(), Some("1.2"));
        assert_eq!(expand_scientific("12.0e0").as_deref(), Some("12"));

        // numeric_pred: "=", "<>", "<", and "=" without precision_bounds ("1e3").
        let mut binds = Vec::new();
        let mut push = |v: &str| {
            binds.push(v.to_string());
            format!("?{}", binds.len())
        };
        assert_eq!(
            numeric_pred("x", "=", "5.0", &mut push),
            "(x >= ?1 AND x < ?2)"
        );
        assert_eq!(
            numeric_pred("x", "<>", "5.0", &mut push),
            "(x < ?3 OR x >= ?4)"
        );
        assert_eq!(numeric_pred("x", "<", "5.0", &mut push), "x < ?5");
        assert_eq!(numeric_pred("x", "=", "1e3", &mut push), "x = ?6");

        // date_bounds & valid_time_tail edges.
        assert_eq!(
            date_bounds("2024-06"),
            Some((
                "2024-06-01T00:00:00Z".into(),
                Some("2024-07-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-04-30"),
            Some((
                "2024-04-30T00:00:00Z".into(),
                Some("2024-05-01T00:00:00Z".into())
            ))
        );
        assert_eq!(
            date_bounds("2024-06-15T10:30"),
            Some(("2024-06-15T10:30".into(), None))
        );
        assert_eq!(
            date_bounds("2024-06-15T10:30:05.123+05:30"),
            Some(("2024-06-15T10:30:05.123+05:30".into(), None))
        );
        for bad in [
            "2024-06-15Txx:00Z",
            "2024-06-15T25:00Z",
            "2024-06-15T10:xxZ",
            "2024-06-15T10:60Z",
            "2024-06-15T10:30:xxZ",
            "2024-06-15T10:30:61Z",
            "2024-06-15T10:30:00.Z",
            "2024-06-15T10:30:00+0200",
            "2024-06-15T10:30:00+xx:00",
            "2024-06-15T10:30:00+02:xx",
            "2024-06-15T10:30:00+25:00",
            "2024-06-15T10:30:00X",
        ] {
            assert_eq!(date_bounds(bad), None, "expected None for {bad}");
            assert_eq!(normalize_fhir_ts(bad, UtcFormat::IsoZ), None, "ts {bad}");
        }
        assert_eq!(
            normalize_fhir_ts("2024-02-30T00:00:00Z", UtcFormat::IsoZ),
            None
        );
        assert_eq!(
            normalize_fhir_ts("2024-06-15T10:30", UtcFormat::IsoZ).as_deref(),
            Some("2024-06-15T10:30:00.000000Z")
        );
        assert_eq!(
            normalize_fhir_ts("9999-12-31T23:00:00-02:00", UtcFormat::IsoZ),
            None
        );

        // date_range_utc with date-only (Some(hi)) and minute-precision (+60s).
        assert_eq!(
            date_range_utc("2024-06-15", UtcFormat::Space),
            Some((
                "2024-06-15 00:00:00.000000".into(),
                Some("2024-06-16 00:00:00.000000".into())
            ))
        );
        assert_eq!(
            date_range_utc("2024-06-15T10:30Z", UtcFormat::IsoZ),
            Some((
                "2024-06-15T10:30:00.000000Z".into(),
                Some("2024-06-15T10:31:00.000000Z".into())
            ))
        );
        // date_range_ymd with a full timestamp + year-rollover + invalid full dateTime + short UTC parse.
        assert_eq!(
            date_range_ymd("2024-06-15T23:00:00-02:00"),
            Some(("2024-06-16".into(), Some("2024-06-17".into())))
        );
        assert_eq!(
            date_bounds("2024-12-31"),
            Some((
                "2024-12-31T00:00:00Z".into(),
                Some("2025-01-01T00:00:00Z".into())
            ))
        );
        assert_eq!(date_bounds("2024-02-30T10:00:00Z"), None);
        assert_eq!(parse_fhir_datetime_utc("short"), None);

        // classify_reference remaining branches.
        let patient_only = vec!["Patient".to_string()];
        assert_eq!(
            classify_reference(None, "https://example.org/Patient/1", &patient_only),
            Ok(ReferenceMatch::Url("https://example.org/Patient/1"))
        );
        assert_eq!(
            classify_reference(None, "Group/1", &patient_only),
            Ok(ReferenceMatch::Never)
        );
        assert_eq!(
            classify_reference(Some("Patient"), "123", &patient_only),
            Ok(ReferenceMatch::Typed {
                ty: "Patient",
                id: "123"
            })
        );
        assert_eq!(
            classify_reference(None, "123", &[]),
            Ok(ReferenceMatch::BareId("123"))
        );
    }
}
