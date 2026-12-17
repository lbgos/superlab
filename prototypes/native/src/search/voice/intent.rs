//! Veto unsafe or conversational speech before looking up a name. Field dictation never enters here.

fn listed(word: &str, list: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

pub(super) fn refuse(words: &[&str]) -> bool {
    const ACTIONS: &str = "
        power boot halt stop start suspend resume kill reset cycle shutdown shut off turn wake sleep destroy
        apply approve execute install update upgrade run signout logout sign logoff disconnect
        erase wipe clear trash drop discard remove overwrite rewrite replace save
        send sent submit post publish share forward reply click вихід выход выйти вийти стоп пуск";
    // Inflected actions. Check every position, even inside a search request.
    const STEMS: &str = "
        reboot restart delet overwrit sending applying submitting
        выключ отключ выруб включ погаси вимк вмик увімк виключ перезап перезаг перезавант ребут рестарт
        запуст запуск останов зупин заверш убей убить вбий питани живлен погас подними підніми
        примен застос накат онови обнови підтвер подтверд одобри схвалити
        разлог вилог выйд вийд удал видал стер зітри сотри очист знищ замени заміни перепиш запиши сохрани збереж
        отправ пошли посла передай надіш відправ надсил скинь опублик опублік відпові ответь нажми натисн";
    words.iter().any(|w| listed(w, ACTIONS) || STEMS.split_whitespace().any(|s| w.starts_with(s)))
        || words.windows(2).any(|w| matches!(w, ["log", "out" | "off"] | ["over", "write"]))
}

pub(super) fn conversation(words: &[&str]) -> bool {
    const CUES: &str = "
        not no never don't dont didn't isn't without why when how where what who which is was were are did does
        about yesterday tomorrow think remember if and or then
        не нет ні если якщо про что що почему чому когда коли сколько скільки где де зачем навіщо
        вчера вчора был було были или або чи потом потім";
    words.iter().any(|w| listed(w, CUES))
}

pub(super) fn filler(word: &str) -> bool {
    listed(
        word,
        "please kindly uh um hey okay ok so well just now ладно ок окей так ну ану пожалуйста будь ласка давай давайте сейчас зараз",
    )
}

pub(super) fn search(word: &str) -> bool {
    listed(word, "search find найди знайди поищи пошукай ищи шукай поиск пошук")
}

pub(super) fn descriptor(word: &str) -> bool {
    listed(word, "page screen section tab страницу страница вкладку вкладка сторінку сторінка раздел розділ")
}

// A bare destination needs no verb. A direction, addressee or polite request can introduce
// it with a verb we have never seen. Don't discard an arbitrary sentence before a name.
fn imperative(word: &str) -> bool {
    listed(word, "show open visit display load view goto bring check launch see switch jump navigate go")
        || (!word.ends_with("ли") && ["и", "і", "й", "ь", "те", "імо"].iter().any(|end| word.ends_with(end)))
}

pub(super) fn request(prefix: &[&str]) -> bool {
    let mut words = prefix;
    let polite = match words {
        ["could" | "would" | "will" | "can", "you", rest @ ..]
        | ["можеш" | "можешь" | "можете" | "можно" | "можна", rest @ ..] => {
            words = rest;
            true
        }
        _ => false,
    };
    let [verb, rest @ ..] = words else { return true };
    if listed(verb, "i we they he she it you я мы ми він он она вона они вони") {
        return false;
    }
    let directed = |w: &str| listed(w, "me us to up over into on at the my на в у до к мне мені меня мене");
    if rest.len() > 3 || !rest.iter().all(|w| directed(w)) {
        return false;
    }
    polite || directed(verb) || !rest.is_empty() || imperative(verb)
}
