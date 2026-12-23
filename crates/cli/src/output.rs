//! Sortie lisible. Sujets, noms et adresses viennent de mails hostiles : aucun caractère de
//! contrôle n'atteint le terminal.

use serde_json::Value;

/// Retire les séquences d'échappement et les caractères de mise en forme invisibles.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' | '\r' => ' ',
            c if c.is_control() => '?',
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '?',
            c => c,
        })
        .collect()
}

/// Comme [`clean`], en gardant les retours à la ligne : pour le corps d'un message.
pub fn clean_block(text: &str) -> String {
    text.lines().map(clean).collect::<Vec<_>>().join("\n")
}

/// La valeur d'un champ, prête à afficher. Les listes sont jointes, les objets adresse aussi.
pub fn field(value: &Value, name: &str) -> String {
    clean(&show(&value[name]))
}

fn show(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().map(show).collect::<Vec<_>>().join(", "),
        Value::Object(o) => match (o.get("name"), o.get("address")) {
            (Some(Value::String(n)), Some(Value::String(a))) => format!("{n} <{a}>"),
            (_, Some(Value::String(a))) => a.clone(),
            _ => value.to_string(),
        },
        other => other.to_string(),
    }
}

pub fn bytes(n: u64) -> String {
    let units = ["o", "Kio", "Mio", "Gio", "Tio"];
    let mut unit = 0;
    let mut scaled = n;
    let mut rest = 0;
    while scaled >= 1024 && unit < units.len() - 1 {
        rest = scaled % 1024;
        scaled /= 1024;
        unit += 1;
    }
    match unit {
        0 => format!("{n} o"),
        _ => format!("{scaled},{} {}", rest * 10 / 1024, units[unit]),
    }
}

/// Colonnes alignées, sans cadre.
pub fn table(headers: &[&str], rows: &[Vec<String>]) {
    if rows.is_empty() {
        println!("(rien)");
        return;
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count().min(60));
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (i, (cell, width)) in cells.iter().zip(&widths).enumerate() {
            let short: String = cell.chars().take(60).collect();
            if i + 1 == widths.len() {
                out.push_str(&short);
            } else {
                out.push_str(&format!("{short:<width$}  "));
            }
        }
        println!("{}", out.trim_end());
    };
    line(headers.to_vec());
    for row in rows {
        line(row.iter().map(String::as_str).collect());
    }
}

/// Un tableau à partir d'une liste JSON : (titre, champ).
pub fn list(items: &Value, columns: &[(&str, &str)]) {
    let headers: Vec<&str> = columns.iter().map(|c| c.0).collect();
    let rows: Vec<Vec<String>> = items
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| columns.iter().map(|c| field(item, c.1)).collect())
        .collect();
    table(&headers, &rows);
}

pub fn pairs(value: &Value, names: &[(&str, &str)]) {
    for (title, name) in names {
        println!("{title:<16} {}", field(value, name));
    }
}

pub fn json(value: &Value) {
    println!("{value:#}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_sequences_are_neutralised() {
        let subject = "a\u{1b}]0;titre\u{7}b\r\nc\u{202e}d";
        let shown = clean(subject);
        assert!(!shown.chars().any(char::is_control));
        assert!(!shown.contains('\u{202e}'));
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(bytes(12), "12 o");
        assert_eq!(bytes(1536), "1,5 Kio");
    }
}
