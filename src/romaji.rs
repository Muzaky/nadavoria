//! Japanese lyrics in Latin letters: a dictionary says how the words are read.

use std::{
    fs,
    io::{self, Read},
    path::{Component, Path},
};

use flate2::read::DeflateDecoder;
use lindera::{dictionary::load_fs_dictionary, mode::Mode, segmenter::Segmenter};

use crate::{
    error::{Error, Result},
    net::Http,
    update::{self, Release},
};

/// Of the same version as the crate in Cargo.toml and the folder in `Paths::dictionary`.
const DICTIONARY: &str = "https://github.com/lindera/lindera/releases/download/v7.4.3/lindera-ipadic-7.4.3.zip";
const SIZE: u64 = 10_519_913;
const SHA256: &str = "645f711b3e5f17deae814ffe64acbdb333b730122e5c1782d61d9c20eeccbc30";

/// Hepburn. What is small comes after another kana, see `latin`.
const TABLE: &str = "ア a イ i ウ u エ e オ o カ ka キ ki ク ku ケ ke コ ko サ sa シ shi ス su セ se ソ so \
    タ ta チ chi ツ tsu テ te ト to ナ na ニ ni ヌ nu ネ ne ノ no ハ ha ヒ hi フ fu ヘ he ホ ho \
    マ ma ミ mi ム mu メ me モ mo ヤ ya ユ yu ヨ yo ラ ra リ ri ル ru レ re ロ ro ワ wa ヰ i ヱ e ヲ o ン n \
    ガ ga ギ gi グ gu ゲ ge ゴ go ザ za ジ ji ズ zu ゼ ze ゾ zo ダ da ヂ ji ヅ zu デ de ド do \
    バ ba ビ bi ブ bu ベ be ボ bo パ pa ピ pi プ pu ペ pe ポ po ヴ vu \
    ァ a ィ i ゥ u ェ e ォ o ャ ya ュ yu ョ yo ヮ wa ヵ ka ヶ ka";

/// A word of a line, with what the dictionary says of it. Empty or `*` where it says nothing.
#[derive(Clone, Copy)]
struct Word<'a> {
    surface: &'a str,
    /// The part of speech, and which kind of it.
    pos: &'a str,
    kind: &'a str,
    /// The form that dictionaries list.
    base: &'a str,
    /// In kana: as it is written, and as it is spoken.
    read: &'a str,
    said: &'a str,
}

fn is_kana(c: char) -> bool {
    matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ')
}

/// Whether a song is. Chinese lyrics have no kana, but for a の now and then.
pub fn is_japanese<'a>(lines: impl Iterator<Item = &'a str>) -> bool {
    lines.filter(|l| l.chars().any(|c| is_kana(c) && c != 'の')).nth(1).is_some()
}

fn is_read(c: char) -> bool {
    is_kana(c) || matches!(c, '一'..='龯' | '々')
}

/// The line cut at its spaces, and around what is not Japanese: the dictionary knows neither.
fn pieces(line: &str) -> Vec<&str> {
    let wide = |c: char| matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}');
    let mut out = vec![];
    for part in line.split_whitespace() {
        if !out.is_empty() {
            out.push(" ");
        }
        let (mut start, mut at) = (0, 0);
        while at < part.len() {
            at += part[at..].find(|c| !wide(c)).unwrap_or(part.len() - at);
            let other = &part[at..];
            let other = &other[..other.find(wide).unwrap_or(other.len())];
            let end = at + other.len();
            // Numbers and marks stay with the Japanese.
            if other.contains(char::is_alphabetic) {
                if at > start {
                    at = end - other.trim_start_matches(['!', '?', ',', '.', '…', ')', '~']).len();
                    out.push(&part[start..at]);
                }
                out.push(&part[at..end]);
                start = end;
            }
            at = end;
        }
        if start < part.len() {
            out.push(&part[start..]);
        }
    }
    out
}

fn latin(kana: &str) -> String {
    let mut out = String::new();
    // After a small ッ, and after a ン.
    let (mut double, mut nasal) = (false, false);
    for c in kana.chars() {
        let c = match c {
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            'ぁ'..='ゖ' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            '、' => ',',
            '。' => '.',
            '「' | '」' | '『' | '』' => '"',
            '・' | '　' => ' ',
            '〜' => '~',
            c => c,
        };
        let was_nasal = std::mem::replace(&mut nasal, c == 'ン');
        match c {
            'ッ' => {
                double = true;
                continue;
            }
            'ー' => {
                out.extend(out.chars().last().filter(|v| "aiueo".contains(*v)));
                continue;
            }
            _ => {}
        }
        let double = std::mem::take(&mut double);
        let mut table = TABLE.split_whitespace();
        let Some(sound) = table.find(|k| k.chars().eq([c])).filter(|_| !c.is_ascii()).and_then(|_| table.next()) else {
            out.push(c);
            continue;
        };
        let after = |ends: &[&str]| ends.iter().any(|e| out.ends_with(e));
        let vowel = &sound[sound.len() - 1..];
        // What replaces the vowel before it.
        let joined = match c {
            'ャ' | 'ュ' | 'ョ' | 'ァ' | 'ゥ' | 'ェ' | 'ォ' if after(&["shi", "chi", "ji"]) => Some(vowel.into()),
            'ャ' | 'ュ' | 'ョ' if out.len() > 1 && after(&["i"]) => Some(sound.into()),
            'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' if after(&["fu", "vu", "tsu", "te", "de", "to", "do"]) => {
                Some(vowel.into())
            }
            'ィ' | 'ェ' | 'ォ' if out == "u" || after(&[" u"]) => Some(format!("w{vowel}")),
            _ => None,
        };
        if let Some(joined) = joined {
            out.pop();
            out += &joined;
            continue;
        }
        if was_nasal && sound.starts_with(['a', 'i', 'u', 'e', 'o', 'y']) {
            out.push('\'');
        }
        if double && !sound.starts_with(['a', 'i', 'u', 'e', 'o', 'n']) {
            out += if sound.starts_with("ch") { "t" } else { &sound[..1] };
        }
        out += sound;
    }
    out
}

/// The line in Latin letters. Endings stay with their word, all else stands apart.
fn join(words: &[Word]) -> String {
    let mut out: Vec<String> = vec![];
    // The word before takes the next one to it.
    let mut open = true;
    let mut before: Option<&Word> = None;
    for w in words {
        if w.surface.trim().is_empty() {
            open = false;
            before = None;
            continue;
        }
        let read = if matches!(w.read, "" | "*") { w.surface } else { w.read };
        let mut kana: Vec<char> = read.chars().collect();
        // The particles は and へ are not spoken as they are written.
        if w.said.chars().count() == kana.len() {
            for (k, said) in kana.iter_mut().zip(w.said.chars()) {
                if matches!((*k, said), ('ハ', 'ワ') | ('ヘ', 'エ')) {
                    *k = said;
                }
            }
        }
        let mark = !w.surface.chars().any(char::is_alphanumeric);
        let opens = w.surface.ends_with(['「', '『', '（', '(']) || mark && before.is_none();
        // 飲んだ, which is not the だ of 静かだ.
        let past = w.surface == "だ" && before.is_some_and(|b| b.pos == "動詞" && b.surface.ends_with('ん'));
        let ending = match (w.pos, w.kind) {
            ("助動詞", _) => past || !matches!(w.base, "だ" | "です" | "じゃん"),
            (_, "接続助詞") => matches!(w.surface, "て" | "で" | "ば" | "ちゃ" | "たって"),
            (_, "接尾") => true,
            ("動詞", "非自立") => matches!(w.base, "てる" | "でる" | "ちゃう" | "じゃう" | "とく" | "てく"),
            _ => false,
        };
        match out.last_mut() {
            Some(last) if open || before.is_some() && (ending || mark && !opens) => last.extend(kana),
            _ => out.push(kana.into_iter().collect()),
        }
        open = opens || w.pos == "接頭詞";
        before = Some(w);
    }
    out.iter().map(|w| latin(w)).collect::<Vec<_>>().join(" ")
}

/// The most that is taken, unpacked; the dictionary has about half of it.
const MOST: u64 = 100 << 20;

/// Unpacks a zip into `to`, file by file, so that no more than the zip itself is in memory. It knows what the
/// dictionary's has: stored and deflated files, listed at the end. Nothing may lie outside `to`.
fn unzip(zip: &[u8], to: &Path, most: u64) -> Result<()> {
    let wrong = || Error::Refused("The dictionary could not be unpacked".into());
    let bytes = |at: usize, len: usize| at.checked_add(len).and_then(|end| zip.get(at..end)).ok_or_else(wrong);
    let short = |at| bytes(at, 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let long = |at| bytes(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    // The end record; a comment may follow it.
    let mut ends = (0..zip.len().saturating_sub(21)).rev().take(1 << 16);
    let end = ends.find(|&at| zip[at..].starts_with(b"PK\x05\x06")).ok_or_else(wrong)?;
    let (mut at, mut total) = (long(end + 16)?, 0);
    for _ in 0..short(end + 10)? {
        if bytes(at, 4)? != b"PK\x01\x02" {
            return Err(wrong());
        }
        let (method, packed, size) = (short(at + 10)?, long(at + 20)?, long(at + 24)? as u64);
        let (length, local) = (short(at + 28)?, long(at + 42)?);
        let name = std::str::from_utf8(bytes(at + 46, length)?).map_err(|_| wrong())?;
        at += 46 + length + short(at + 30)? + short(at + 32)?;
        // Plain names below `to` only: no "..", no root, and no drive or backslash, which Windows would take apart.
        let plain = Path::new(name).components().all(|c| matches!(c, Component::Normal(_)));
        total += size;
        if !plain || name.contains(['\\', ':']) || total > most {
            return Err(wrong());
        }
        let path = to.join(name);
        if name.ends_with('/') {
            fs::create_dir_all(path)?;
            continue;
        }
        if bytes(local, 4)? != b"PK\x03\x04" {
            return Err(wrong());
        }
        let data = bytes(local + 30 + short(local + 26)? + short(local + 28)?, packed)?;
        let from: Box<dyn Read + '_> = match method {
            0 => Box::new(data),
            8 => Box::new(DeflateDecoder::new(data)),
            _ => return Err(wrong()),
        };
        fs::create_dir_all(path.parent().ok_or_else(wrong)?)?;
        let mut file = fs::File::create(path)?;
        // One more than it says, to see that it has no more.
        if io::copy(&mut from.take(size + 1), &mut file)? != size {
            return Err(wrong());
        }
        // Else a power cut can leave the folder in its place with empty files.
        file.sync_all()?;
    }
    Ok(())
}

/// Unpacks the dictionary beside its place and moves it there, so that it is never there in part.
fn put(zip: &[u8], dir: &Path) -> Result<()> {
    let new = dir.with_extension("new");
    let _ = fs::remove_dir_all(&new);
    let done = unzip(zip, &new, MOST).and_then(|()| Ok(fs::rename(new.join("lindera-ipadic"), dir)?));
    let _ = fs::remove_dir_all(&new);
    done
}

/// Reads Japanese. The dictionary stays on the disk; the system brings in what is looked up.
pub struct Reader(Segmenter);

impl Reader {
    /// With the dictionary in `dir`, which is fetched if it is not there.
    pub fn open(http: &Http, dir: &Path) -> Result<Reader> {
        if !dir.is_dir() {
            let dictionary = Release {
                version: String::new(),
                page: String::new(),
                notes: String::new(),
                url: DICTIONARY.into(),
                size: SIZE,
                sha256: SHA256.into(),
            };
            put(&update::fetch(http, &dictionary, |_| ())?, dir)?;
        }
        Self::load(dir).ok_or_else(|| {
            // The next try gets it anew.
            let _ = fs::remove_dir_all(dir);
            Error::Refused("Its files are damaged. Try again".into())
        })
    }

    /// Nothing if the files are damaged, which lindera itself does not always see.
    fn load(dir: &Path) -> Option<Reader> {
        let mut head = [0; 2];
        fs::File::open(dir.join("matrix.mtx")).ok()?.read_exact(&mut head).ok()?;
        // With zeros here, lindera panics at the first line.
        if head != [0xff; 2] {
            return None;
        }
        let reader = Reader(Segmenter::new(Mode::Normal, load_fs_dictionary(dir).ok()?, None));
        (reader.read("東京は雨") == "toukyou wa ame").then_some(reader)
    }

    /// The line in Latin letters, or nothing if there is no Japanese in it.
    pub fn read(&self, line: &str) -> String {
        if !line.contains(is_read) {
            return String::new();
        }
        // The dictionary reads these as numbers.
        let mut text = line.to_string();
        for (people, read) in [("二人", "ふたり"), ("一人", "ひとり")] {
            // 二人称 is a word of its own.
            let kept = format!("{people}称");
            text = text.split(&kept).map(|t| t.replace(people, read)).collect::<Vec<_>>().join(&kept);
        }
        let mut found: Vec<(String, Vec<String>)> = vec![];
        for piece in pieces(&text) {
            if !piece.contains(is_read) {
                found.push((piece.into(), vec![]));
                continue;
            }
            let Ok(tokens) = self.0.segment(piece.into()) else { return String::new() };
            found.extend(tokens.into_iter().map(|mut t| {
                let details = t.details().into_iter().map(String::from).collect();
                (t.surface.into_owned(), details)
            }));
        }
        let words: Vec<Word> = found
            .iter()
            .map(|(surface, d)| {
                let at = |i: usize| d.get(i).map_or("", String::as_str);
                Word { surface, pos: at(0), kind: at(1), base: at(6), read: at(7), said: at(8) }
            })
            .collect();
        join(&words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_japanese_is_japanese() {
        let is = |l: &[&str]| is_japanese(l.iter().copied());
        assert!(is(&["雨が降る", "la la la", "ソラ"]));
        assert!(!is(&["我的天空", "下雨了"]), "Chinese has no kana");
        assert!(!is(&["鮮の每日", "我の家"]), "a lone の is a fashion in Chinese");
        assert!(!is(&["하늘", "sky", ""]));
    }

    #[test]
    fn kana_in_latin_letters() {
        for (kana, want) in [
            ("トウキョウ", "toukyou"),
            ("スーパー", "suupaa"),
            ("ズット", "zutto"),
            ("マッチャ", "matcha"),
            ("コンヤ", "kon'ya"),
            ("コンナ", "konna"),
            ("アッ", "a"),
            ("ヂカヅク", "jikazuku"),
            ("しゃしん", "shashin"),
            ("ティッシュ", "tisshu"),
            ("チェロ", "chero"),
            ("ウィンク", "winku"),
            ("ファン", "fan"),
            ("ジェット", "jetto"),
            ("ＡＢ！", "AB!"),
            ("「ア、イ。」", "\"a,i.\""),
            ("I love you", "I love you"),
            ("노래", "노래"),
            ("ー", ""),
            ("ッ", ""),
            ("ァ", "a"),
            ("", ""),
        ] {
            assert_eq!(latin(kana), want, "{kana}");
        }
    }

    #[test]
    fn what_is_not_japanese_is_kept_whole() {
        for (line, want) in [
            ("say 君を", vec!["say", " ", "君を"]),
            ("ba-ba-baby don't 空", vec!["ba-ba-baby", " ", "don't", " ", "空"]),
            ("空でI’m \"free\"!海", vec!["空で", "I’m", " ", "\"free\"!", "海"]),
            ("100年の　café", vec!["100年の", " ", "café"]),
            (" 空... ", vec!["空..."]),
            ("空!baby(海)", vec!["空!", "baby(", "海)"]),
            ("", vec![]),
        ] {
            assert_eq!(pieces(line), want, "{line}");
        }
    }

    #[test]
    fn a_mark_at_the_start_belongs_to_what_follows() {
        let sky = w("空", "名詞", "一般", "空", "ソラ", "ソラ");
        let mark = |m| w(m, "記号", "一般", "*", "*", "*");
        assert_eq!(join(&[mark("\""), sky, mark("\""), mark(" "), mark("-"), mark(" "), sky]), "\"sora\" - sora");
    }

    /// surface, part of speech, its kind, base form, reading, how it is spoken
    const fn w<'a>(
        surface: &'a str,
        pos: &'a str,
        kind: &'a str,
        base: &'a str,
        read: &'a str,
        said: &'a str,
    ) -> Word<'a> {
        Word { surface, pos, kind, base, read, said }
    }

    #[test]
    fn words_and_particles() {
        let line = [
            w("空", "名詞", "一般", "空", "ソラ", "ソラ"),
            w("は", "助詞", "係助詞", "は", "ハ", "ワ"),
            w("、", "記号", "読点", "、", "、", "、"),
            w("待っ", "動詞", "自立", "待つ", "マッ", "マッ"),
            w("て", "助詞", "接続助詞", "て", "テ", "テ"),
            w("い", "動詞", "非自立", "いる", "イ", "イ"),
            w("た", "助動詞", "*", "た", "タ", "タ"),
            w("baby", "名詞", "一般", "*", "*", "*"),
            w("!", "名詞", "サ変接続", "*", "*", "*"),
        ];
        assert_eq!(join(&line), "sora wa, matte ita baby!");
        let line = [
            w("「", "記号", "括弧開", "「", "「", "「"),
            w("家", "名詞", "一般", "家", "イエ", "イエ"),
            w("へ", "助詞", "格助詞", "へ", "ヘ", "エ"),
            w("」", "記号", "括弧閉", "」", "」", "」"),
            w("静か", "名詞", "形容動詞語幹", "静か", "シズカ", "シズカ"),
            w("だ", "助動詞", "*", "だ", "ダ", "ダ"),
        ];
        assert_eq!(join(&line), "\"ie e\" shizuka da");
        let drank = [w("飲ん", "動詞", "自立", "飲む", "ノン", "ノン"), w("だ", "助動詞", "*", "だ", "ダ", "ダ")];
        assert_eq!(join(&drank), "nonda", "not the だ of 静かだ");
    }

    /// A zip as far as `unzip` reads it: each file's header and bytes, then the list of them.
    fn zip(files: &[(&str, u16, &[u8])]) -> Vec<u8> {
        let (mut out, mut list) = (vec![], vec![]);
        for &(name, method, data) in files {
            let mut packed = data.to_vec();
            if method == 8 {
                let mut to = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
                std::io::Write::write_all(&mut to, data).unwrap();
                packed = to.finish().unwrap();
            }
            let at = out.len() as u32;
            let mut head = [method.to_le_bytes().as_slice(), &[0; 8]].concat();
            head.extend((packed.len() as u32).to_le_bytes());
            head.extend((data.len() as u32).to_le_bytes());
            head.extend((name.len() as u16).to_le_bytes());
            head.extend([0; 2]);
            out.extend([b"PK\x03\x04".as_slice(), &[0; 4], &head, name.as_bytes(), &packed].concat());
            list.extend(
                [b"PK\x01\x02".as_slice(), &[0; 6], &head, &[0; 10], &at.to_le_bytes(), name.as_bytes()].concat(),
            );
        }
        let (at, size, count) = (out.len() as u32, list.len() as u32, files.len() as u16);
        out.extend(list);
        out.extend([b"PK\x05\x06".as_slice(), &[0; 4], &count.to_le_bytes(), &count.to_le_bytes()].concat());
        out.extend([size.to_le_bytes(), at.to_le_bytes()].concat());
        out.extend([0; 2]);
        out
    }

    #[test]
    fn the_dictionary_is_unpacked_into_its_place() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("dictionary");
        let long = "sora ".repeat(1000);
        let packed = zip(&[
            ("lindera-ipadic/", 0, b""),
            ("lindera-ipadic/a", 0, b"stored"),
            ("lindera-ipadic/b", 8, long.as_bytes()),
        ]);
        put(&packed, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "stored");
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), long);
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1, "nothing is left beside it");
    }

    #[test]
    fn a_zip_that_is_wrong_or_reaches_out_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let to = d.path().join("to");
        let takes = |zip: &[u8], most| unzip(zip, &to, most).is_ok();
        assert!(takes(&zip(&[("a", 8, b"four")]), 4));
        for name in ["../out", "a/../../out", "/out", "\\out", "a\\..\\..\\out", "C:out"] {
            assert!(!takes(&zip(&[(name, 0, b"x")]), 100), "{name}");
        }
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1, "nothing beside the folder");
        assert!(!takes(&zip(&[("a", 0, b"four"), ("b", 0, b"four")]), 7), "too much in all");
        assert!(!takes(&zip(&[("a", 12, b"x")]), 100), "another method");
        let good = zip(&[("a", 8, b"four")]);
        for said in [3u32, 5] {
            let mut bad = good.clone();
            let at = bad.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
            bad[at + 24..at + 28].copy_from_slice(&said.to_le_bytes());
            assert!(!takes(&bad, 100), "says {said} bytes");
        }
        for cut in [0, 10, good.len() / 2, good.len() - 1] {
            assert!(!takes(&good[..cut], 100), "cut at {cut}");
        }
    }

    #[test]
    fn half_a_dictionary_is_never_opened() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("dictionary");
        assert!(put(b"no zip", &dir).is_err());
        assert!(!dir.exists());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0, "nothing is left behind");
    }
}
