//! Shared key for a spoken name and an indexed label. Never transliterate free dictation or a search term.
use super::fold;
use crate::shell::route::Page;

pub(super) fn key(name: &str) -> String {
    let mut result = String::new();
    for ch in fold(name).chars() {
        result.push_str(match ch {
            'а' => "a",
            'б' => "b",
            'в' => "v",
            'г' | 'ґ' => "g",
            'д' => "d",
            'е' | 'э' => "e",
            'ё' => "yo",
            'є' => "ye",
            'ж' => "zh",
            'з' => "z",
            'и' | 'і' => "i",
            'ї' => "yi",
            'й' | 'ы' => "y",
            'к' => "k",
            'л' => "l",
            'м' => "m",
            'н' => "n",
            'о' => "o",
            'п' => "p",
            'р' => "r",
            'с' => "s",
            'т' => "t",
            'у' => "u",
            'ф' => "f",
            'х' => "kh",
            'ц' => "ts",
            'ч' => "ch",
            'ш' => "sh",
            'щ' => "shch",
            'ю' => "yu",
            'я' => "ya",
            'ь' | 'ъ' => "",
            _ => {
                if ch.is_alphanumeric() {
                    result.push(ch);
                }
                continue;
            }
        });
    }
    result
}

// A translated name still has to resolve through the palette. Index the aliases with
// the same key as dynamic names so either script and word breaks work both ways.
fn aliases() -> &'static std::collections::HashMap<String, String> {
    use std::{collections::HashMap, sync::OnceLock};
    static ALIASES: OnceLock<HashMap<String, String>> = OnceLock::new();
    ALIASES.get_or_init(|| {
        let mut names = HashMap::new();
        for (name, alternatives) in [
            (Page::Hosts.label(), "hosts|servers|хосты|хостов|хости|хостів|серверы|сервери|флит|фліт"),
            (Page::Storage.label(), "сторедж|сторейдж|сторадж|сторидж|хранилище|хранилища|сховище|сховища"),
            (Page::Backups.label(), "backup|бекапс|бекапы|бекапи|бекап|бекапами|бекапов|бекапів"),
            (Page::Backups.label(), "резервные копии|резервными копиями|резервні копії|резервними копіями|резервное копирование|резервне копіювання"),
            (Page::Forge.label(), "фордж|форж|forge queue|job queue|очередь|черга"),
            (Page::Agents.label(), "agents|агенты|агенти|агентов|агентів|эй ай|ей ай|ии|ші"),
            (Page::Notes.label(), "заметки|заметок|заметками|нотатки|нотаток|нотатками|ноутс"),
            (Page::Maintenance.label(), "обслуживание|обслуговування|техобслуживание|технічне обслуговування|мейнтенанс|мейнтененс|мейнтенс"),
            (Page::Code.label(), "т3 код|т3|код"),
            (Page::Bots.label(), "боты|боти|ботов|ботів|ботами"),
            (Page::Browser.label(), "браузер|веб браузер|web browser"),
            (Page::Settings.label(), "настройки|настроек|налаштування|налаштувань|preferences|сеттинги"),
            ("appearance", "внешний вид|внешнего вида|зовнішній вигляд|зовнішнього вигляду|оформление|вигляд"),
            (Page::Workloads.label(), "рабочие нагрузки|робочі навантаження"),
            (Page::Activity.label(), "review|approvals|log|activity log|согласования|одобрения|схвалення|погодження|ревью|ревю|огляд|перегляд|обзор"),
            (Page::Activity.label(), "активность|активності|активність|діяльність|журнал|журнал событий|журнал подій|лог|логи"),
            (Page::Home.label(), "home assistant|дом|дім|умный дом|розумний дім|хоум|хоум ассистент|хоум асистент"),
        ] {
            for alias in alternatives.split('|').chain([name]) {
                names.insert(key(alias), fold(name));
            }
        }
        names
    })
}

pub(super) fn alias(words: &str) -> &str {
    aliases().get(&key(words)).map_or(words, String::as_str)
}

pub(super) fn token(word: &str) -> &str {
    match word {
        "хост" | "сервер" | "server" | "node" | "узел" | "вузол" => "host",
        "container" | "контейнер" | "гостя" | "гость" | "гість" => "guest",
        "пространство" | "простір" => "space",
        "note" | "заметка" | "заметку" | "нотатка" | "нотатку" => "note",
        "new" | "новая" | "нова" | "нову" | "новую" => "new",
        _ => alias(word),
    }
}

pub(super) fn anchor(word: &str) -> bool {
    aliases().contains_key(&key(word))
        || matches!(token(word), "host" | "guest" | "note")
        || word.ends_with(|c: char| c.is_ascii_digit())
        || matches!(word, "pve" | "пве" | "pv" | "пв" | "п" | "пи" | "пі")
}

fn digit(word: &str) -> Option<char> {
    Some(match word {
        "zero" | "ноль" | "нуль" => '0',
        "one" | "один" => '1',
        "two" | "to" | "too" | "два" | "две" | "дві" => '2',
        "three" | "три" => '3',
        "four" | "четыре" | "чотири" => '4',
        "five" | "пять" | "п'ять" => '5',
        "six" | "шесть" | "шість" => '6',
        "seven" | "семь" | "сім" => '7',
        "eight" | "восемь" | "вісім" => '8',
        "nine" | "девять" | "дев'ять" => '9',
        _ => return None,
    })
}

pub(super) fn identifiers(words: &[&str]) -> String {
    let mut parts = Vec::new();
    let mut iter = words.iter().copied().peekable();
    while let Some(word) = iter.next() {
        let mut id = word.to_owned();
        if matches!(word, "пи" | "пі" | "пэ" | "pee")
            && iter.next_if(|s| matches!(*s, "ви" | "ві" | "вэ" | "vee")).is_some()
        {
            iter.next_if(|s| matches!(*s, "и" | "і" | "е" | "э" | "e"));
            id = "pve".into();
        }
        if word.chars().count() == 1 && word.starts_with(char::is_alphabetic) {
            while let Some(letter) = iter.next_if(|s| s.chars().count() == 1 && s.starts_with(char::is_alphabetic)) {
                id.push_str(letter);
            }
        }
        let latin = key(&id);
        let prefix = latin.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = &latin[prefix.len()..];
        let prefix = match prefix {
            "pv" | "pivi" | "pivei" | "pivii" | "pevee" | "peevee" | "peeveee" => "pve",
            "tee" | "ti" => "t",
            "siti" => "ct",
            other => other,
        };
        if matches!(prefix, "pve" | "ct" | "vm" | "lxc" | "t") {
            id = format!("{prefix}{digits}");
            if digits.is_empty()
                && let Some(next) = iter.peek()
            {
                if let Some(n) = digit(next) {
                    id.push(n);
                    iter.next();
                } else if next.bytes().all(|c| c.is_ascii_digit()) {
                    id.push_str(next);
                    iter.next();
                }
            }
        }
        parts.push(id)
    }
    parts.join(" ")
}
