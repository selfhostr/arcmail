use arcmail_core::Timestamp;

/// Lit un INTERNALDATE (`17-Jul-1996 02:44:25 -0700`). `None` si illisible : la date est facultative.
pub(crate) fn parse_internal_date(s: &str) -> Option<Timestamp> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut parts = s.split_ascii_whitespace();
    let (date, time, zone) = (parts.next()?, parts.next()?, parts.next()?);
    let mut date = date.split('-');
    let day: i64 = number(date.next()?, 1, 31)?;
    let month_name = date.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == month_name)?;
    let month = i64::try_from(month).ok()? + 1;
    let year: i64 = number(date.next()?, 0, 9999)?;
    let mut time = time.split(':');
    let hour = number(time.next()?, 0, 23)?;
    let minute = number(time.next()?, 0, 59)?;
    let second = number(time.next()?, 0, 60)?;
    let (sign, digits) = match zone.split_at_checked(1)? {
        ("+", d) => (1, d),
        ("-", d) => (-1, d),
        _ => return None,
    };
    if digits.len() != 4 {
        return None;
    }
    let zone = number(digits, 0, 9999)?;
    let offset = sign * (zone / 100 * 3600 + zone % 100 * 60);

    // Jours depuis 1970 (algorithme civil, année commençant en mars).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

fn number(s: &str, min: i64, max: i64) -> Option<i64> {
    s.parse().ok().filter(|n| (min..=max).contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_internal_date("01-Jan-1970 00:00:00 +0000"), Some(0));
        assert_eq!(
            parse_internal_date("17-Jul-1996 02:44:25 -0700"),
            Some(837_596_665)
        );
        assert_eq!(
            parse_internal_date(" 1-Mar-2024 01:00:00 +0100"),
            Some(1_709_251_200)
        );
        for bad in [
            "",
            "32-Jan-2020 00:00:00 +0000",
            "1-Foo-2020 0:0:0 +0000",
            "é é é",
        ] {
            assert_eq!(parse_internal_date(bad), None, "{bad}");
        }
    }
}
