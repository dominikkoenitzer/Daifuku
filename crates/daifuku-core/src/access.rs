//! Who may change a file, read from its owner and access list in the text
//! form Windows gives them, SDDL.

/// The accounts besides Administrators, SYSTEM and `own` that `sddl` lets
/// change a file or say who may, each as `sddl` writes it. An owner may always
/// give the right to themselves. What this does not know counts as such a
/// right, and a text that is no owner and access list as one of `?`.
#[must_use]
pub fn others_who_may_write(sddl: &str, own: &str) -> Vec<String> {
    let trusted = |who: &str| matches!(who, "BA" | "SY") || who.eq_ignore_ascii_case(own);
    let unread = || vec!["?".to_owned()];
    let Some((owner, list)) = sddl
        .strip_prefix("O:")
        .and_then(|rest| rest.split_once("D:"))
    else {
        return unread();
    };
    // A group may stand between the owner and the list; it has no right.
    let owner = owner.split("G:").next().unwrap_or_default();
    let mut others = Vec::new();
    if !trusted(owner) {
        others.push(owner.to_owned());
    }
    // The flags of the list come first. One without entries but a flag may
    // let in everyone, as a list that is not there does.
    let Some(start) = list.find('(') else {
        return unread();
    };
    for entry in list[start..].split_inclusive(')') {
        let Some(entry) = entry.strip_prefix('(').and_then(|e| e.strip_suffix(')')) else {
            return unread();
        };
        let fields: Vec<&str> = entry.split(';').collect();
        let &[kind, _, rights, _, _, who] = fields.as_slice() else {
            return unread();
        };
        let may = match kind {
            // One that denies gives nothing.
            "D" => false,
            "A" => !only_reads(rights),
            _ => true,
        };
        // The rights of the owner are the owner's, who was looked at.
        if may && !trusted(who) && who != "OW" && !others.iter().any(|o| o == who) {
            others.push(who.to_owned());
        }
    }
    others
}

/// Whether `rights`, a number or two-letter codes in a row, let nobody change
/// a file: reading its data, attributes and access list, and running it.
fn only_reads(rights: &str) -> bool {
    /// Writing data, appending, writing attributes of either kind, deleting,
    /// changing the access list or the owner, and the generic write and all.
    const WRITE: u32 = 0x2
        | 0x4
        | 0x10
        | 0x40
        | 0x100
        | 0x1_0000
        | 0x4_0000
        | 0x8_0000
        | 0x1000_0000
        | 0x4000_0000;
    if let Some(hex) = rights.strip_prefix("0x") {
        return u32::from_str_radix(hex, 16).is_ok_and(|mask| mask & WRITE == 0);
    }
    rights.len().is_multiple_of(2)
        && rights.as_bytes().chunks(2).all(|code| {
            matches!(
                code,
                b"FR" | b"FX" | b"GR" | b"GX" | b"RC" | b"CC" | b"SW" | b"WP" | b"LO"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "S-1-5-21-1-2-3-1001";
    const THEM: &str = "S-1-5-21-1-2-3-1002";
    const ADMINS: &str = "(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;BU)";

    fn others(sddl: &str) -> Vec<String> {
        others_who_may_write(sddl, ME)
    }

    #[test]
    fn a_config_install_leaves_is_only_its_user_s() {
        // As setup::config_sddl writes them, for a user and for nobody.
        let mine = format!("O:BAD:P{ADMINS}(A;;0x12019f;;;{ME})");
        assert!(others(&mine).is_empty());
        assert!(others(&format!("O:BAD:P{ADMINS}")).is_empty());
        assert_eq!(others_who_may_write(&mine, THEM), [ME]);
    }

    #[test]
    fn the_owner_counts_whatever_the_list_says() {
        assert!(others(&format!("O:{ME}D:P{ADMINS}")).is_empty());
        assert_eq!(others(&format!("O:{THEM}D:P{ADMINS}")), [THEM]);
        assert!(others(&format!("O:BAG:SYD:P{ADMINS}")).is_empty());
        assert_eq!(others(&format!("O:{THEM}G:SYD:P{ADMINS}")), [THEM]);
    }

    #[test]
    fn any_right_to_change_the_file_counts_and_reading_does_not() {
        for rights in [
            "FA", "FW", "GA", "GW", "0x2", "0x40000", "FRDC", "FRSD", "WD", "WO", "FRX",
        ] {
            let sddl = format!("O:BAD:P{ADMINS}(A;;{rights};;;WD)");
            assert_eq!(others(&sddl), ["WD"], "{rights}");
        }
        for rights in ["FR", "FRFX", "GR", "0x1200a9", "RC"] {
            let sddl = format!("O:BAD:P{ADMINS}(A;;{rights};;;WD)");
            assert!(others(&sddl).is_empty(), "{rights}");
        }
        // Denied gives nothing, and a kind not known gives everything.
        assert!(others("O:BAD:(D;;FA;;;WD)(A;;FA;;;BA)").is_empty());
        assert_eq!(others("O:BAD:(XA;;FR;;;WD;(x))"), ["?"]);
    }

    #[test]
    fn each_right_to_change_the_file_counts_on_its_own() {
        for right in [
            "0x2",
            "0x4",
            "0x10",
            "0x40",
            "0x100",
            "0x10000",
            "0x40000",
            "0x80000",
            "0x10000000",
            "0x40000000",
        ] {
            let sddl = format!("O:BAD:P{ADMINS}(A;;{right};;;WD)");
            assert_eq!(others(&sddl), ["WD"], "{right}");
        }
    }

    #[test]
    fn everyone_who_may_write_is_named_once() {
        let sddl = format!("O:BAD:P{ADMINS}(A;;FA;;;WD)(A;;FW;;;{THEM})(A;;GW;;;WD)");
        assert_eq!(others(&sddl), ["WD", THEM]);
    }

    #[test]
    fn a_text_that_does_not_read_lets_someone_else_in() {
        for sddl in [
            "",
            "O:BA",
            "D:P(A;;FA;;;BA)",
            "O:BAD:",
            "O:BAD:NO_ACCESS_CONTROL",
            "O:BAD:P(A;;FA",
        ] {
            assert_eq!(others(sddl), ["?"], "{sddl}");
        }
    }
}
