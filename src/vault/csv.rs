use super::record::Record;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const LIMIT: u64 = 4 * 1024 * 1024;
const INVALID: &str = "This file is not a supported password CSV.";
const TOO_LARGE: &str = "The Vault CSV file is too large.";

pub(super) fn read(path: &Path) -> Result<String, &'static str> {
    let info = path.metadata().map_err(|_| INVALID)?;
    if !info.is_file() {
        return Err(INVALID);
    }
    if info.len() > LIMIT {
        return Err(TOO_LARGE);
    }
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|_| INVALID)?;
    if data.len() as u64 > LIMIT {
        return Err(TOO_LARGE);
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn rows(source: &str) -> Result<Vec<Vec<String>>, &'static str> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = source.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted => {
                if chars.next_if_eq(&'"').is_some() {
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            _ if quoted => field.push(ch),
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\n' | '\r' => {
                if ch == '\r' {
                    chars.next_if_eq(&'\n');
                }
                row.push(std::mem::take(&mut field));
                if row.iter().any(|cell| !cell.trim().is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => field.push(ch),
        }
    }
    if quoted {
        return Err(INVALID);
    }
    row.push(field);
    if row.iter().any(|cell| !cell.trim().is_empty()) {
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn import(source: &str, record: &mut Record) -> Result<(usize, usize), &'static str> {
    let rows = rows(source)?;
    let (header, rows) = rows.split_first().ok_or(INVALID)?;
    let names: Vec<_> = header
        .iter()
        .map(|name| name.trim().to_lowercase())
        .collect();
    let column = |aliases: &[&str]| {
        names
            .iter()
            .position(|name| aliases.contains(&name.as_str()))
    };
    let website = column(&["url", "login_uri", "website", "uri", "web site"]).ok_or(INVALID)?;
    let password = column(&["password", "login_password"]).ok_or(INVALID)?;
    let note = column(&["notes", "note", "extra", "comments"]);
    let two_step = column(&["login_totp", "totp", "otpauth"]);
    let item_type = column(&["type"]);
    let username_columns: Vec<_> = names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            ["username", "login_username", "user name", "login", "email"]
                .contains(&name.as_str())
                .then_some(index)
        })
        .collect();
    let mut imported = 0;
    for row in rows {
        let cell = |index: Option<usize>| {
            index
                .and_then(|index| row.get(index))
                .map(String::as_str)
                .unwrap_or_default()
        };
        let kind = cell(item_type).trim().to_lowercase();
        if !matches!(kind.as_str(), "" | "login" | "password") {
            continue;
        }
        let username = username_columns
            .iter()
            .map(|index| cell(Some(*index)).trim())
            .find(|value| !value.is_empty())
            .unwrap_or_default();
        imported += usize::from(record.import_login(
            cell(Some(website)).trim(),
            username,
            cell(Some(password)),
            cell(note).trim(),
            cell(two_step).trim(),
        ));
    }
    Ok((imported, rows.len() - imported))
}
