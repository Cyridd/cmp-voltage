// SPDX-License-Identifier: GPL-3.0-or-later
use crate::Settings;
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path};
const BUILTIN: &str = include_str!("../../../config/profiles.conf");
const KEYS: [&str; 5] = [
    "power_w",
    "core_offset",
    "mem_offset",
    "clock_min",
    "clock_max",
];

pub fn read_profiles(text: &str) -> Result<BTreeMap<String, Settings>, String> {
    let mut sections = BTreeMap::<String, BTreeMap<usize, String>>::new();
    let mut section = None;
    let mut previous = None;
    for (i, raw_line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = raw_line.trim();
        let error = |detail: &str| format!("Profile configuration, line {}: {detail}", i + 1);
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        if let (Some(name), Some((field, last_indent))) = (section, previous)
            && indent > last_indent
        {
            let value = sections
                .get_mut(name)
                .and_then(|opts| opts.get_mut(&field))
                .ok_or_else(|| error("missing option"))?;
            value.push(' ');
            value.push_str(line);
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let (name, _) = header
                .rsplit_once(']')
                .ok_or_else(|| error("unclosed section"))?;
            if name.is_empty() || sections.insert(name.into(), BTreeMap::new()).is_some() {
                return Err(error("empty or duplicate section"));
            }
            section = Some(name);
            previous = None;
            continue;
        }
        let name = section.ok_or_else(|| error("missing section"))?;
        let (key, value) = line
            .split_once(['=', ':'])
            .ok_or_else(|| error("expected key = integer"))?;
        let field = KEYS
            .iter()
            .position(|k| key.trim().eq_ignore_ascii_case(k))
            .ok_or_else(|| error(&format!("unknown key {key}")))?;
        if sections
            .get_mut(name)
            .ok_or_else(|| error("missing section"))?
            .insert(field, value.trim().into())
            .is_some()
        {
            return Err(error("duplicate key"));
        }
        previous = Some((field, indent));
    }
    let defaults = sections.remove("DEFAULT").unwrap_or_default();
    sections
        .into_iter()
        .map(|(name, mut values)| {
            for (key, raw) in &defaults {
                values.entry(*key).or_insert_with(|| raw.clone());
            }
            let mut fields = [None; 5];
            for (key, raw) in values {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                // ConfigParser's integer values can contain digit separators.
                let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
                if digits
                    .split('_')
                    .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err(format!(
                        "Profile {name}: {} requires a whole number",
                        KEYS[key]
                    ));
                }
                fields[key] = Some(trimmed.replace('_', "").parse().map_err(|_| {
                    format!("Profile {name}: {} is outside the integer range", KEYS[key])
                })?);
            }
            Ok((name, Settings::from_values(fields)))
        })
        .collect()
}
pub fn profiles(path: Option<&Path>) -> Result<BTreeMap<String, Settings>, String> {
    if path == Some(Path::new("-")) {
        let text = std::io::read_to_string(std::io::stdin().lock()).map_err(|e| e.to_string())?;
        return read_profiles(&text);
    }
    let default;
    let file = match path {
        Some(p) => p,
        None => {
            default = crate::platform::default_profile_path()?;
            &default
        }
    };
    match fs::read_to_string(file) {
        Ok(s) => read_profiles(&s),
        Err(e) if path.is_none() && e.kind() == ErrorKind::NotFound => read_profiles(BUILTIN),
        Err(e) => Err(format!("Cannot read {}: {e}", file.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_profiles_keep_their_meaning() {
        let p = read_profiles(BUILTIN).unwrap();
        assert_eq!(p["stock"], Settings::default());
        assert_eq!(p["efficient"].power_w, Some(150));
        assert_eq!(p["quiet"].clock_max, Some(1500));
    }
    #[test]
    fn inherited_defaults_can_be_cleared() {
        let p = read_profiles("\u{feff}[DEFAULT]\nCore_Offset : +80\n[a]\n[b]\ncore_offset =\n")
            .unwrap();
        assert_eq!(p["a"].core_offset, Some(80));
        assert_eq!(p["b"], Settings::default());
    }
    #[test]
    fn reject_malformed_profiles() {
        for text in [
            "power_w=100",
            "[x]\nv=3",
            "[x]\npower_w=1.5",
            "[x]\npower_w=150\nPOWER_W=130",
            "[x]\n[x]",
        ] {
            assert!(read_profiles(text).is_err());
        }
    }
}

#[cfg(test)]
#[test]
fn configparser_numeric_continuation_and_section_comment() {
    let p =
        read_profiles("[quiet] # load profile\nclock_max =\n    1_500\ncore_offset=+80\n").unwrap();
    assert_eq!(p["quiet"].clock_max, Some(1500));
    assert_eq!(p["quiet"].core_offset, Some(80));
}
