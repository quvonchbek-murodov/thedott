use crate::models::SshHost;

const OPTIONS_WITH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// Turns a typed `ssh …` command into a host, so the app can offer to save it.
pub fn host(command: &str) -> Option<SshHost> {
    if command.contains(['|', ';', '&', '<', '>', '$', '`', '"', '\'', '\\']) {
        return None;
    }
    let mut words = command.split(' ').filter(|word| !word.is_empty());
    if words.next() != Some("ssh") {
        return None;
    }

    let mut host = SshHost::default();
    let mut destination = None;
    while let Some(word) = words.next() {
        let Some(flags) = word.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            // Options may follow the destination. A second plain word starts the remote command.
            if destination.is_some() {
                break;
            }
            destination = Some(word);
            continue;
        };
        let Some((index, flag)) = flags.char_indices().find(|(_, flag)| OPTIONS_WITH_VALUE.contains(*flag)) else {
            continue;
        };
        let value = match &flags[index + flag.len_utf8()..] {
            "" => words.next()?,
            attached => attached,
        };
        match flag {
            'p' => host.port = value.parse().ok(),
            'l' => host.user = value.into(),
            'i' => host.identity_file = value.into(),
            'J' => host.jump_host = value.into(),
            // Control commands and queries don't open a session.
            'O' | 'Q' => return None,
            // These change where or how `ssh` connects.
            'o' | 'F' | 'b' | 'B' => {
                let separator = if host.other_options.is_empty() { "" } else { " " };
                host.other_options += &format!("{separator}-{flag} {value}");
            }
            _ => {}
        }
    }

    let mut target = destination?;
    let is_url = target.starts_with("ssh://");
    if is_url {
        target = target["ssh://".len()..].trim_end_matches('/');
    }
    if let Some((user, rest)) = target.rsplit_once('@') {
        host.user = user.into();
        target = rest;
    }
    if is_url && let Some((address, port)) = target.rsplit_once(':') {
        host.port = Some(port.parse().ok()?);
        target = address;
    }
    host.address = target.into();
    host.problem().is_none().then_some(host)
}
