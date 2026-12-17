//! Descend only into the containers of edited fields. Raw JSON keeps newer
//! fields, number spellings, string escapes and unknown array entries intact.
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{
    Value,
    value::{RawValue, to_raw_value},
};
use std::{collections::BTreeMap, io};

pub(crate) type Document = BTreeMap<String, Box<RawValue>>;
type Items = Vec<Box<RawValue>>;

fn conflict() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn read<T: DeserializeOwned + Default>(doc: &Document, key: &str) -> io::Result<T> {
    match doc.get(key) {
        Some(v) => serde_json::from_str(v.get()).map_err(|_| conflict()),
        None => Ok(T::default()),
    }
}

fn set(doc: &mut Document, key: &str, value: &impl Serialize) -> io::Result<()> {
    doc.insert(key.to_owned(), to_raw_value(value)?);
    Ok(())
}

pub(super) fn apply(seen: &mut Document, disk: &mut Document, before: &Value, after: &Value) -> io::Result<()> {
    let old = before.as_object().ok_or_else(conflict)?;
    let new = after.as_object().ok_or_else(conflict)?;
    for key in old.keys().chain(new.keys().filter(|k| !old.contains_key(*k))) {
        let (a, b) = (old.get(key), new.get(key));
        if a == b {
            continue;
        }
        if let (Some(a), Some(b)) = (a, b)
            && a.is_object()
            && b.is_object()
        {
            let (mut left, mut right) = (read(seen, key)?, read(disk, key)?);
            apply(&mut left, &mut right, a, b)?;
            set(seen, key, &left)?;
            set(disk, key, &right)?;
        } else if matches!(key.as_str(), "machines" | "home_highlights" | "mods")
            && (key != "mods" || a.is_some() && seen.contains_key(key) && disk.contains_key(key))
        {
            let (mut left, mut right) = (read(seen, key)?, read(disk, key)?);
            items(key, &mut left, &mut right, entries(a), entries(b))?;
            for (doc, list) in [(&mut *seen, left), (&mut *disk, right)] {
                if list.is_empty() && b.is_none() {
                    doc.remove(key);
                } else {
                    set(doc, key, &list)?;
                }
            }
        } else {
            if seen.get(key).map(|v| v.get()) != disk.get(key).map(|v| v.get()) {
                return Err(conflict());
            }
            for doc in [&mut *seen, &mut *disk] {
                if let Some(v) = b {
                    set(doc, key, v)?;
                } else {
                    doc.remove(key);
                }
            }
        }
    }
    Ok(())
}

fn entries(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn items(key: &str, seen: &mut Items, disk: &mut Items, old: &[Value], new: &[Value]) -> io::Result<()> {
    let same = |a: &Value, b: &Value| match key {
        "machines" => {
            a["key"] == b["key"] && a["hub"].as_str().unwrap_or_default() == b["hub"].as_str().unwrap_or_default()
        }
        "home_highlights" => a["entity_id"] == b["entity_id"],
        _ => a == b,
    };
    let find = |list: &Items, needle: &Value| {
        list.iter().position(|raw| serde_json::from_str::<Value>(raw.get()).is_ok_and(|v| same(needle, &v)))
    };
    for a in old {
        let b = new.iter().find(|b| same(a, b));
        if b == Some(a) {
            continue;
        }
        let i = find(seen, a).ok_or_else(conflict)?;
        let j = find(disk, a).ok_or_else(conflict)?;
        if let Some(b) = b {
            let mut left = serde_json::from_str(seen[i].get())?;
            let mut right = serde_json::from_str(disk[j].get())?;
            apply(&mut left, &mut right, a, b)?;
            seen[i] = to_raw_value(&left)?;
            disk[j] = to_raw_value(&right)?;
        } else {
            if seen[i].get() != disk[j].get() {
                return Err(conflict());
            }
            disk.remove(j);
            seen.remove(i);
        }
    }
    for b in new.iter().filter(|b| !old.iter().any(|a| same(a, b))) {
        if find(disk, b).is_some() {
            return Err(conflict());
        }
        seen.push(to_raw_value(b)?);
        disk.push(to_raw_value(b)?);
    }
    Ok(())
}
