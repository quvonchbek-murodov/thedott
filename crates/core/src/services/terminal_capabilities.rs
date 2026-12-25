/// How programs begin to ask what the terminal can do, by the names of terminfo in hexadecimal. They ask because the
/// database of a server often doesn’t know the terminal:
/// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Device-Control-functions>
pub(super) const QUESTION: &[u8] = b"\x1bP+q";
/// Programs ask for a handful at once.
const LARGEST_COUNT: usize = 64;

/// What neovim, vim, fish and the tools of kitty ask for, and what else xterm’s entry in terminfo leaves out.
/// Nothing is in here that the terminal doesn’t do. `None` for what it simply has.
const CAPABILITIES: [(&str, Option<&str>); 26] = [
    // The same as in `TERM`.
    ("TN", Some("xterm-256color")),
    ("name", Some("xterm-256color")),
    ("Co", Some("256")),
    ("colors", Some("256")),
    // Bits for each of red, green and blue.
    ("RGB", Some("8")),
    ("Tc", None),
    ("setrgbf", Some("\\E[38:2:%p1%d:%p2%d:%p3%dm")),
    ("setrgbb", Some("\\E[48:2:%p1%d:%p2%d:%p3%dm")),
    // Underlines of other shapes and colors.
    ("Su", None),
    ("Smulx", Some("\\E[4:%p1%dm")),
    ("Setulc", Some("\\E[58:2:%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%d%;m")),
    ("sitm", Some("\x1b[3m")),
    ("ritm", Some("\x1b[23m")),
    // Copying.
    ("Ms", Some("\\E]52;%p1%s;%p2%s\\E\\\\")),
    // The shape and the color of the cursor.
    ("Ss", Some("\\E[%p1%d q")),
    ("Se", Some("\x1b[0 q")),
    ("Cs", Some("\\E]12;%p1%s\\007")),
    ("Cr", Some("\x1b]112\x07")),
    // Pastes and the focus.
    ("BE", Some("\x1b[?2004h")),
    ("BD", Some("\x1b[?2004l")),
    ("PS", Some("\x1b[200~")),
    ("PE", Some("\x1b[201~")),
    ("fe", Some("\x1b[?1004h")),
    ("fd", Some("\x1b[?1004l")),
    // Asked for by fish. The second is the system of the terminal, not that of the server.
    ("indn", Some("\\E[%p1%dS")),
    ("query-os-name", Some("Darwin")),
];

/// Answers each name on its own, as other terminals do, because some programs only look for the one they wait for.
/// `names` is what follows the start of the question.
pub(super) fn answer(names: &str) -> String {
    names.split(';').take(LARGEST_COUNT).map(answer_one).collect()
}

/// Values with parameters are sent as they are in the source of terminfo, others as the bytes they stand for.
fn answer_one(encoded: &str) -> String {
    // Only hexadecimal digits go back, so that nobody can make the terminal type something.
    let Some(name) = decoded(encoded) else { return "\x1bP0+r\x1b\\".into() };
    match CAPABILITIES.iter().find(|(known, _)| known.as_bytes() == name) {
        Some((_, Some(value))) => {
            let value: String = value.bytes().map(|byte| format!("{byte:02X}")).collect();
            format!("\x1bP1+r{encoded}={value}\x1b\\")
        }
        Some((_, None)) => format!("\x1bP1+r{encoded}\x1b\\"),
        None => format!("\x1bP0+r{encoded}\x1b\\"),
    }
}

fn decoded(encoded: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = encoded.as_bytes().as_chunks::<2>();
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let byte = |[high, low]: &[u8; 2]| Some((digit(*high)? * 16 + digit(*low)?) as u8);
    if pairs.is_empty() || !rest.is_empty() { None } else { pairs.iter().map(byte).collect() }
}
