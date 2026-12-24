//! English-Japanese dictionary backed by `ejdict-hand`.
//!
//! Loads the public-domain tab-separated file (`headword<TAB>sense / sense / ...`)
//! completely into memory at startup (~45k headwords, ~4 MB) from `EJDICT_PATH`.
//!
//! Because `ejdict-hand` carries no part-of-speech metadata, `DictEntry::pos` is
//! `None`, and inflected surface tokens are resolved against candidate base forms
//! present in the loaded headword map.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    DictEntry, DictSense, Dictionary, inflection_candidates, is_japanese, normalize_surface,
};

/// Sense delimiter inside an `ejdict-hand` definition line.
const SENSE_SEPARATOR: &str = " / ";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Emphasized,
    Plain,
    Abbreviation,
}

pub struct EjDict {
    entries: HashMap<String, Vec<String>>,
}

impl EjDict {
    pub fn from_env() -> Result<Self> {
        let path = std::env::var("EJDICT_PATH")
            .context("EJDICT_PATH is not set (run inside nix develop)")?;
        Self::open(path)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = File::open(path).with_context(|| {
            format!(
                "failed to open the English-Japanese dictionary: {}",
                path.display()
            )
        })?;
        let dictionary = Self::read(BufReader::new(file)).with_context(|| {
            format!(
                "failed to read the English-Japanese dictionary: {}",
                path.display()
            )
        })?;
        tracing::info!(lemmas = dictionary.entries.len(), path = %path.display(), "loaded the English-Japanese dictionary");
        Ok(dictionary)
    }

    fn read(reader: impl BufRead) -> Result<Self> {
        type RankedSenses = ((Rank, bool), Vec<String>);
        let mut rows: HashMap<String, Vec<RankedSenses>> = HashMap::new();
        for line in reader.lines() {
            let line = line?;
            let Some((headword, meaning)) = line.split_once('\t') else {
                continue;
            };
            let senses: Vec<String> = meaning
                .split(SENSE_SEPARATOR)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if senses.is_empty() {
                continue;
            }
            let spellings = spellings(headword);
            let rank = rank(&spellings, meaning);
            for (index, word) in spellings.into_iter().enumerate() {
                let word = word.to_lowercase();
                let mut senses = senses.clone();
                senses.sort_by_key(|sense| refers_to(sense, &word));
                let group = rows.entry(word).or_default();
                if !group.iter().any(|(_, existing)| *existing == senses) {
                    group.push(((rank, index > 0), senses));
                }
            }
        }

        let entries: HashMap<String, Vec<String>> = rows
            .into_iter()
            .map(|(word, mut group)| {
                group.sort_by_key(|(key, _)| *key);
                (word, group.into_iter().flat_map(|(_, s)| s).collect())
            })
            .collect();
        ensure!(
            !entries.is_empty(),
            "the English-Japanese dictionary is empty"
        );
        Ok(Self { entries })
    }

    fn senses_for(&self, word: &str) -> Vec<DictSense> {
        let Some(senses) = self.entries.get(word) else {
            return Vec::new();
        };
        let mut pending: Vec<_> = senses.iter().rev().collect();
        let mut visited = HashSet::from([word.to_owned()]);
        let mut resolved = Vec::new();
        while let Some(definition) = pending.pop() {
            if resolved
                .iter()
                .any(|sense: &DictSense| sense.definition == *definition)
            {
                continue;
            }
            resolved.push(DictSense {
                definition: definition.clone(),
                synonyms: Vec::new(),
                examples: Vec::new(),
            });
            if let Some(reference) = without_leading_annotations(definition).strip_prefix('=') {
                let target = reference.trim().to_lowercase();
                if visited.insert(target.clone())
                    && let Some(senses) = self.entries.get(&target)
                {
                    pending.extend(senses.iter().rev());
                }
            }
        }
        resolved
    }
}

fn spellings(headword: &str) -> Vec<&str> {
    let mut depth = 0;
    headword
        .split(|c: char| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            c == ',' && depth == 0
        })
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .collect()
}

fn without_leading_annotations(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        let close = match text.chars().next() {
            Some('《') => '》',
            Some('〈') => '〉',
            Some('【') => '】',
            _ => return text,
        };
        let Some(end) = text.find(close) else {
            return text;
        };
        text = &text[end + close.len_utf8()..];
    }
}

fn refers_to(sense: &str, word: &str) -> bool {
    without_leading_annotations(sense)
        .strip_prefix('=')
        .map(|reference| reference.trim_start().to_lowercase())
        .and_then(|reference| reference.strip_prefix(word).map(str::to_owned))
        .is_some_and(|rest| {
            !rest
                .trim_start()
                .starts_with(|c: char| c.is_ascii_alphanumeric())
        })
}

fn rank(spellings: &[&str], meaning: &str) -> Rank {
    let capitalized = |word: &&str| word.starts_with(|c: char| c.is_uppercase());
    let abbreviated = spellings
        .iter()
        .any(|word| capitalized(word) && !word.contains(char::is_lowercase));
    let body = without_leading_annotations(meaning);
    let expanded =
        spellings.iter().any(capitalized) && body.starts_with(|c: char| c.is_ascii_alphabetic());
    if abbreviated || expanded {
        Rank::Abbreviation
    } else if has_emphasized_translation(meaning) {
        Rank::Emphasized
    } else {
        Rank::Plain
    }
}

fn has_emphasized_translation(meaning: &str) -> bool {
    let mut depth: usize = 0;
    let mut emphasized = false;
    for c in meaning.chars() {
        match c {
            '《' | '〈' | '【' | '(' | '（' | '[' | '［' => depth += 1,
            '》' | '〉' | '】' | ')' | '）' | ']' | '］' => depth = depth.saturating_sub(1),
            '『' => emphasized = true,
            '』' => emphasized = false,
            _ if emphasized && depth == 0 && is_japanese(c) => return true,
            _ => {}
        }
    }
    false
}

impl Dictionary for EjDict {
    fn id(&self) -> &'static str {
        "ejdict"
    }

    fn display_name(&self) -> &str {
        "ejdict-hand (English-Japanese)"
    }

    fn lookup(&self, surface: &str) -> Vec<DictEntry> {
        let cleaned = normalize_surface(surface);
        if cleaned.is_empty() {
            return Vec::new();
        }

        // Prefer an exact surface match first, falling back through de-inflected
        // candidates in order and returning the first hit.
        for candidate in inflection_candidates(&cleaned) {
            if self.entries.contains_key(&candidate) {
                return vec![DictEntry {
                    senses: self.senses_for(&candidate),
                    lemma: candidate,
                    pos: None,
                    ipa_us: None,
                    source: "ejdict".to_string(),
                }];
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn require_bundled_dicts() -> bool {
        std::env::var("OVERHEAR_REQUIRE_BUNDLED_DICTS").as_deref() == Ok("1")
    }

    fn dict() -> Option<EjDict> {
        match EjDict::from_env() {
            Ok(dict) => Some(dict),
            Err(err) if require_bundled_dicts() => {
                panic!("OVERHEAR_REQUIRE_BUNDLED_DICTS=1 but EJDICT_PATH failed: {err}")
            }
            Err(_) => None,
        }
    }

    #[test]
    fn parses_self_contained_fixture() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("ejdict.txt");
        std::fs::write(&path, "dog\t犬\ncolour\t=color\ncolor\t色\n").unwrap();
        let dict = EjDict::open(&path).unwrap();
        let entries = dict.lookup("dog");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].lemma, "dog");
        assert!(entries[0].senses[0].definition.contains("犬"));
    }

    #[test]
    fn looks_up_a_plain_word() {
        let Some(d) = dict() else {
            eprintln!("EJDICT_PATH is not set; skipping");
            return;
        };
        let entries = d.lookup("hear");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].lemma, "hear");
        assert!(entries[0].pos.is_none(), "EJDict has no part of speech");
        assert!(
            entries[0]
                .senses
                .iter()
                .any(|s| s.definition.contains("聞")),
            "{:?}",
            entries[0].senses.first()
        );
    }

    #[test]
    fn resolves_simple_inflections() {
        let Some(d) = dict() else { return };
        assert_eq!(d.lookup("dogs")[0].lemma, "dog");
        assert_eq!(d.lookup("studies")[0].lemma, "study");
        // Subtitle tokens arrive with trailing punctuation attached.
        assert_eq!(d.lookup("HEARD,")[0].lemma, "heard");
    }

    #[test]
    fn unknown_word_returns_empty() {
        let Some(d) = dict() else { return };
        assert!(d.lookup("zzzqqxyz").is_empty());
    }

    #[test]
    fn ruby_resolves_references_and_keeps_the_original_headword() {
        use std::sync::Arc;

        let dictionary = EjDict {
            entries: HashMap::from([
                ("sceptical".into(), vec!["=skeptical".into()]),
                ("skeptical".into(), vec!["疑い深い,懐疑的な".into()]),
                ("alias".into(), vec!["=sceptical".into()]),
                ("a-bomb".into(), vec!["=atomic bomb".into()]),
                ("atomic bomb".into(), vec!["原子爆弾".into()]),
            ]),
        };
        assert_eq!(dictionary.lookup("sceptical")[0].lemma, "sceptical");
        let registry = super::super::DictionaryRegistry::new(vec![Arc::new(dictionary)]);
        for word in ["sceptical", "alias"] {
            assert_eq!(
                registry
                    .ruby
                    .lookup(&registry, word)
                    .unwrap()
                    .text
                    .as_deref(),
                Some("疑い深い")
            );
        }
        assert_eq!(
            registry
                .ruby
                .lookup(&registry, "A-BOMB")
                .unwrap()
                .text
                .as_deref(),
            Some("原子爆弾")
        );
    }

    #[test]
    fn references_terminate_on_cycles_and_preserve_other_senses() {
        let dictionary = EjDict {
            entries: HashMap::from([
                ("one".into(), vec!["=two".into(), "一つ".into()]),
                ("two".into(), vec!["=one".into(), "二つ".into()]),
                ("missing".into(), vec!["=absent".into(), "不足".into()]),
            ]),
        };
        let entries = dictionary.lookup("one");
        let definitions: Vec<_> = entries[0]
            .senses
            .iter()
            .map(|s| s.definition.as_str())
            .collect();
        assert_eq!(definitions, ["=two", "=one", "二つ", "一つ"]);
        assert_eq!(dictionary.lookup("missing")[0].senses[1].definition, "不足");
    }

    fn read(text: &str) -> EjDict {
        EjDict::read(text.as_bytes()).unwrap()
    }

    fn definitions(dictionary: &EjDict, word: &str) -> Vec<String> {
        dictionary
            .lookup(word)
            .into_iter()
            .flat_map(|entry| entry.senses)
            .map(|sense| sense.definition)
            .collect()
    }

    #[test]
    fn ordinary_words_come_before_abbreviations_spelled_the_same() {
        let dictionary = read(
            "AM,A.M.\tante meridiem 午前 / 『午前』\n\
             SALT\tStrategic Arms Limitation Talks戦略兵器制限交渉\n\
             Lab\tLabour Party(英国の)労働党\n\
             SAT\tScholastic Aptitude Test\n\
             am\tbe動詞の一人称単数\n\
             lab\t実験室(laboratory)\n\
             salt\t〈U〉『塩』,食塩 / 塩の\n\
             sat\tsitの過去\u{30fb}過去分詞\n\
             NASA\tアメリカ航空宇宙局\n",
        );
        assert_eq!(
            definitions(&dictionary, "SALT"),
            [
                "〈U〉『塩』,食塩",
                "塩の",
                "Strategic Arms Limitation Talks戦略兵器制限交渉"
            ]
        );
        assert_eq!(definitions(&dictionary, "lab")[0], "実験室(laboratory)");
        assert_eq!(definitions(&dictionary, "am")[0], "be動詞の一人称単数");
        assert_eq!(
            definitions(&dictionary, "sat")[0],
            "sitの過去\u{30fb}過去分詞"
        );
        assert_eq!(definitions(&dictionary, "nasa"), ["アメリカ航空宇宙局"]);
    }

    #[test]
    fn headwords_with_an_emphasized_translation_come_first() {
        let dictionary = read(
            "Bell\tベル(『Alexander Graham』~;米国の科学者)\n\
             China\t『中国』(正式名『the People's Republic of China』)\n\
             Japan\t『日本』\n\
             John\t英国王ジョン(『King~』)\n\
             Job\tヨブ\n\
             Peter\tペテロ(『Saint』(『St.』)~)\n\
             bell\t『鐘』,釣り鐘\n\
             china\t『磁器』(porcelain)\n\
             japan\t黒い漆(うるし)\n\
             job\t(職としての)『職』,勤め口\n\
             john\t手洗い,便所\n\
             peter\tしだいに衰える《+『名』+『out』》\n",
        );
        for (word, expected) in [
            ("bell", "『鐘』,釣り鐘"),
            (
                "china",
                "『中国』(正式名『the People's Republic of China』)",
            ),
            ("japan", "『日本』"),
            ("job", "(職としての)『職』,勤め口"),
            ("john", "英国王ジョン(『King~』)"),
            ("peter", "ペテロ(『Saint』(『St.』)~)"),
        ] {
            assert_eq!(definitions(&dictionary, word)[0], expected, "{word}");
        }
    }

    #[test]
    fn every_spelling_in_a_headword_is_looked_up() {
        let dictionary = read(
            "Church of Christ,Scientist\tChristian Science Churchの正式名\n\
             beauty parlor(shop,salon)\t美容院\n\
             flavor,flavour\t(独特の)『風味』,味 / 調味料\n\
             Mediterranean\t=Mediterranean Sea / 地中海地方\n\
             plough,plow\t=plow / 『すき』\n\
             scientist\t『科学者』,自然科学者\n\
             storey,story\t=story (家\u{30fb}建物の)階,階層 / 〈C〉『話』,実話\n\
             WASP,Wasp\tワスプ\n\
             wasp\tスズメバチ\n",
        );
        for word in ["flavor", "flavour", "flavors", "FLAVOUR,"] {
            assert_eq!(
                definitions(&dictionary, word),
                ["(独特の)『風味』,味", "調味料"],
                "{word}"
            );
        }
        assert_eq!(definitions(&dictionary, "plow"), ["『すき』", "=plow"]);
        assert_eq!(definitions(&dictionary, "plough"), ["=plow", "『すき』"]);
        assert_eq!(
            definitions(&dictionary, "story"),
            ["〈C〉『話』,実話", "=story (家\u{30fb}建物の)階,階層"]
        );
        assert_eq!(
            definitions(&dictionary, "scientist"),
            ["『科学者』,自然科学者", "Christian Science Churchの正式名"]
        );
        assert_eq!(
            definitions(&dictionary, "mediterranean"),
            ["=Mediterranean Sea", "地中海地方"]
        );
        assert_eq!(dictionary.lookup("flavours")[0].lemma, "flavour");
        assert!(dictionary.lookup("salon").is_empty());
        assert!(dictionary.lookup("salon)").is_empty());
    }

    #[test]
    fn handles_ejdict_v2_leading_pos_and_ipa_annotations() {
        let dictionary = read(
            "Lab\t《固》【lǽb】Labour Party(英国の)労働党\n\
             lab\t《C》【lǽb】実験室(laboratory)\n\
             storey,story\t《C》=story (家\\u{30fb}建物の)階,階層 / 《C》(事実に基づいた)『話』,実話\n",
        );
        assert_eq!(
            definitions(&dictionary, "lab")[0],
            "《C》【lǽb】実験室(laboratory)"
        );
        assert_eq!(
            definitions(&dictionary, "story"),
            [
                "《C》(事実に基づいた)『話』,実話",
                "《C》=story (家\\u{30fb}建物の)階,階層"
            ]
        );
    }

    #[test]
    fn bundled_dictionary_ruby_prefers_the_ordinary_word() {
        use std::sync::Arc;

        let Some(dictionary) = dict() else { return };
        let registry = super::super::DictionaryRegistry::new(vec![Arc::new(dictionary)]);
        for (word, expected) in [
            ("SALT", "塩"),
            ("flavor.", "風味"),
            ("flavours", "風味"),
            ("job", "職"),
            ("story", "話"),
            ("USA", "アメリカ合衆国"),
            ("cat", "猫"),
            ("net", "網"),
            ("japan", "日本"),
            ("china", "中国"),
        ] {
            assert_eq!(
                registry
                    .ruby
                    .lookup(&registry, word)
                    .unwrap()
                    .text
                    .as_deref(),
                Some(expected),
                "{word}"
            );
        }
    }

    #[test]
    fn resolves_references_in_the_bundled_dictionary() {
        use std::sync::Arc;

        let Some(dictionary) = dict() else { return };
        let registry = super::super::DictionaryRegistry::new(vec![Arc::new(dictionary)]);
        for (word, expected) in [
            ("sceptical", "疑い深い"),
            ("admonishment", "忠告"),
            ("aeroplane", "飛行機"),
            ("A-BOMB", "原子爆弾"),
        ] {
            assert_eq!(
                registry
                    .ruby
                    .lookup(&registry, word)
                    .unwrap()
                    .text
                    .as_deref(),
                Some(expected),
                "{word}"
            );
        }
    }
}
