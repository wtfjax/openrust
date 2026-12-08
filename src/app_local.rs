//! The desktop appearance pickers use installed fonts, and the app reads
//! sent-message statistics from the same conversations as the chat.

use crate::store::Store;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_MAX_BUFFER: u64 = 8 * 1024 * 1024;

pub fn handle(store: &Store, channel: &str) -> Option<Result<Value, String>> {
    Some(match channel {
        "app:list-installed-fonts" => Ok(json!(installed_fonts())),
        "app:get-sent-message-stats" => sent_message_stats(store),
        _ => return None,
    })
}

fn sent_message_stats(store: &Store) -> Result<Value, String> {
    // Routine and workflow deliveries use their own message role, and task
    // conversations live alongside ordinary chats in the messages table.
    store
        .db()
        .query_row(
            "SELECT MIN(created_at), COUNT(*) FROM messages WHERE role = 'user'",
            [],
            |row| {
                let first: Option<i64> = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok(json!({
                    "firstSentAt": first.map(crate::ob::iso),
                    "sentCount": count,
                }))
            },
        )
        .map_err(|error| error.to_string())
}

/// Validate family names before the renderer puts them into a CSS string.
fn font_families<'a>(output: &'a str, symbols: &HashSet<String>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    output
        .lines()
        .map(|line| {
            line.trim_matches(|c: char| {
                // ECMAScript String.trim accepts the BOM but excludes NEL.
                (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}'
            })
        })
        .filter(|family| {
            !family.is_empty()
                && !family.starts_with('.')
                && family.chars().count() <= 128
                && !family.chars().any(|c| {
                    c.is_control() || matches!(c, '"' | '\\' | ';' | '{' | '}' | '<' | '>')
                })
                && !symbols.contains(*family)
                && seen.insert(*family)
        })
        .collect()
}

#[cfg(windows)]
fn powershell(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; {script}"),
    ]);
    command
}

#[cfg(windows)]
fn font_command() -> Command {
    powershell(
        "Add-Type -AssemblyName System.Drawing; \
         $names = [string[]]((New-Object System.Drawing.Text.InstalledFontCollection).Families | ForEach-Object { $_.Name }); \
         [Array]::Sort($names, [StringComparer]::CurrentCulture); \
         $names",
    )
}

#[cfg(target_os = "macos")]
fn font_command() -> Command {
    let mut command = Command::new("/usr/bin/osascript");
    command.args([
        "-l",
        "JavaScript",
        "-e",
        r#"ObjC.import("AppKit"); ObjC.deepUnwrap($.NSFontManager.sharedFontManager.availableFontFamilies).sort((a,b)=>a.localeCompare(b)).join("\n")"#,
    ]);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn font_command() -> Command {
    let mut command = Command::new("fc-list");
    command.args(["--format", "%{family[0]}\\n"]);
    command
}

#[cfg(windows)]
fn windows_symbol_fonts() -> &'static HashSet<String> {
    static SYMBOLS: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
    SYMBOLS.get_or_init(|| {
        let mut command = powershell(
            r"Add-Type -AssemblyName PresentationCore;
              $families = @([System.Windows.Media.Fonts]::SystemFontFamilies);
              try { $families += @([System.Windows.Media.Fonts]::GetFontFamilies((Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts\'))) } catch {};
              foreach ($family in $families) { try { foreach ($typeface in $family.GetTypefaces()) { $glyphs = $null; if ($typeface.TryGetGlyphTypeface([ref]$glyphs) -and $glyphs.Symbol) { $glyphs.Win32FamilyNames.Values } } } catch {} };
              exit 0",
        );
        match font_output(&mut command) {
            Ok(output) => font_families(&output, &HashSet::new())
                .into_iter()
                .map(str::to_owned)
                .collect(),
            Err(error) => {
                eprintln!("The list of symbol fonts did not load: {error}");
                HashSet::new()
            }
        }
    })
}

fn installed_fonts() -> Vec<String> {
    #[cfg(windows)]
    let (output, symbols) = std::thread::scope(|scope| {
        let scan = scope.spawn(windows_symbol_fonts);
        let output = font_output(&mut font_command());
        (output, scan.join().unwrap())
    });

    #[cfg(not(windows))]
    let (output, symbols) = (font_output(&mut font_command()), &HashSet::new());

    let output = match output {
        Ok(output) => output,
        Err(error) => {
            eprintln!("The list of installed fonts did not load: {error}");
            return Vec::new();
        }
    };
    let names = font_families(&output, symbols);
    #[cfg(not(any(windows, target_os = "macos")))]
    let names = {
        let mut names = names;
        names.sort_by_cached_key(|name| name.to_lowercase());
        names
    };
    names.into_iter().map(str::to_owned).collect()
}

fn font_output(command: &mut Command) -> io::Result<String> {
    crate::proc::no_window(command);
    let deadline = Instant::now() + LIST_TIMEOUT;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(LIST_MAX_BUFFER + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = send.send(result);
    });

    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(io::Error::other(status.to_string())),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result.err().unwrap_or_else(command_timeout));
            }
        }
    }

    let bytes = receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| command_timeout())??;
    if bytes.len() as u64 > LIST_MAX_BUFFER {
        return Err(io::Error::other("Installed font list exceeded 8 MiB"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn command_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Installed font scan timed out")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_invalid_private_and_symbol_fonts_and_preserves_order() {
        let symbols = HashSet::from(["Wingdings".to_owned()]);
        let long = "é".repeat(129);
        let limit = "漢".repeat(128);
        let output = format!(
            "\u{feff}École\r\n Arial   \nWingdings\n.Semibold\nÉcole\nBroken\"Font\nBad\u{0085}\n\
             Bad\\Path\nNo;CSS\nCurly{{Font}}\n<Angles>\n{long}\n{limit}\n",
        );
        assert_eq!(font_families(&output, &symbols), ["École", "Arial", &limit]);
    }

    #[test]
    fn counts_human_messages_across_chats_without_counting_agent_or_routine_rows() {
        let store = Store::memory();
        assert_eq!(
            sent_message_stats(&store).unwrap(),
            json!({"firstSentAt": null, "sentCount": 0})
        );
        store
            .db()
            .execute_batch(
                "INSERT INTO messages (agent_id, role, content, created_at) VALUES
                    ('agent', 'routine', 'scheduled', 100),
                    ('agent', 'agent', 'another agent', 200),
                    ('agent', 'assistant', 'reply', 250),
                    ('agent', 'user', 'human message', 1000),
                    ('task', 'user', 'task message', 2000);",
            )
            .unwrap();
        assert_eq!(
            sent_message_stats(&store).unwrap(),
            json!({"firstSentAt": "1970-01-01T00:00:01.000Z", "sentCount": 2})
        );
    }
}
