//! Who may talk to `ctl.sock`. Root always may. Otherwise the peer's uid must
//! belong to the `dockssh` group (listed in /etc/group) or its primary gid must
//! be that group.

/// Pure check, so it can be unit-tested without real users.
/// `passwd` and `group` are the contents of /etc/passwd and /etc/group.
pub fn is_allowed(uid: u32, gid: u32, passwd: &str, group: &str, group_name: &str) -> bool {
    if uid == 0 {
        return true;
    }
    let Some((group_gid, members)) = parse_group(group, group_name) else {
        return false;
    };
    if gid == group_gid {
        return true;
    }
    match passwd_name(passwd, uid) {
        Some(name) => members.iter().any(|m| m == &name),
        None => false,
    }
}

/// Numeric gid of `group_name` in the given /etc/group text.
pub fn group_gid(group: &str, group_name: &str) -> Option<u32> {
    parse_group(group, group_name).map(|(gid, _)| gid)
}

fn parse_group(group: &str, group_name: &str) -> Option<(u32, Vec<String>)> {
    for line in group.lines() {
        let mut parts = line.split(':');
        let name = parts.next()?;
        if name != group_name {
            continue;
        }
        let _password = parts.next()?;
        let gid: u32 = parts.next()?.parse().ok()?;
        let members = parts
            .next()
            .unwrap_or("")
            .split(',')
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .collect();
        return Some((gid, members));
    }
    None
}

fn passwd_name(passwd: &str, uid: u32) -> Option<String> {
    for line in passwd.lines() {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _password = parts.next()?;
        let line_uid: u32 = parts.next()?.parse().ok()?;
        if line_uid == uid {
            return Some(name.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
                          ci:x:1001:1001::/home/ci:/bin/sh\n\
                          other:x:1002:1002::/home/other:/bin/sh\n";
    const GROUP: &str = "root:x:0:\n\
                         dockssh:x:990:ci\n\
                         docker:x:999:\n";

    #[test]
    fn root_is_always_allowed() {
        assert!(is_allowed(0, 0, PASSWD, GROUP, "dockssh"));
    }

    #[test]
    fn listed_member_is_allowed() {
        assert!(is_allowed(1001, 1001, PASSWD, GROUP, "dockssh"));
    }

    #[test]
    fn primary_group_match_is_allowed() {
        assert!(is_allowed(1002, 990, PASSWD, GROUP, "dockssh"));
    }

    #[test]
    fn non_member_is_denied() {
        assert!(!is_allowed(1002, 1002, PASSWD, GROUP, "dockssh"));
    }

    #[test]
    fn unknown_uid_is_denied() {
        assert!(!is_allowed(4242, 4242, PASSWD, GROUP, "dockssh"));
    }

    #[test]
    fn missing_group_denies_everyone_but_root() {
        assert!(!is_allowed(1001, 1001, PASSWD, GROUP, "nope"));
    }
}
