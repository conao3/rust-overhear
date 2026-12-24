use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use super::{DictEntry, DictSense, Dictionary, Pos, wordnet::WordNet};

pub struct JapaneseWordNet {
    wordnet: Arc<WordNet>,
    lemmas: HashMap<(Pos, u64), Vec<String>>,
}

impl JapaneseWordNet {
    pub fn from_env(wordnet: Arc<WordNet>) -> Result<Self> {
        let path = std::env::var("WORDNET_JA_PATH").context("WORDNET_JA_PATH is not set")?;
        let file = File::open(&path)
            .with_context(|| format!("failed to open the Japanese WordNet: {path}"))?;
        Self::read(wordnet, BufReader::new(file))
    }

    fn read(wordnet: Arc<WordNet>, reader: impl BufRead) -> Result<Self> {
        let mut lemmas: HashMap<(Pos, u64), Vec<String>> = HashMap::new();
        for line in reader.lines() {
            let line = line?;
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let fields: Vec<_> = line.split('\t').collect();
            if fields.get(1) != Some(&"jpn:lemma") {
                continue;
            }
            ensure!(fields.len() == 3, "invalid Japanese WordNet entry line");
            let (offset, pos) = fields[0]
                .split_once('-')
                .context("invalid Japanese WordNet synset")?;
            let pos = match pos {
                "n" => Pos::Noun,
                "v" => Pos::Verb,
                "a" | "s" => Pos::Adjective,
                "r" => Pos::Adverb,
                _ => anyhow::bail!("invalid Japanese WordNet part of speech: {pos}"),
            };
            let offset: u64 = offset.parse().context("invalid Japanese WordNet offset")?;
            let lemma = fields[2].trim().replace('+', "");
            ensure!(!lemma.is_empty(), "empty Japanese WordNet headword");
            let translations = lemmas.entry((pos, offset)).or_default();
            if !translations.contains(&lemma) {
                translations.push(lemma);
            }
        }
        ensure!(!lemmas.is_empty(), "the Japanese WordNet is empty");
        tracing::info!(synsets = lemmas.len(), "loaded the Japanese WordNet");
        Ok(Self { wordnet, lemmas })
    }
}

impl Dictionary for JapaneseWordNet {
    fn id(&self) -> &'static str {
        "wordnet-ja"
    }

    fn display_name(&self) -> &str {
        "Japanese WordNet (English-Japanese)"
    }

    fn lookup(&self, surface: &str) -> Vec<DictEntry> {
        self.wordnet
            .lookup_lemmas(surface)
            .into_iter()
            .filter_map(|(lemma, pos)| {
                let senses: Vec<_> = self
                    .wordnet
                    .offsets(pos, &lemma)
                    .iter()
                    .filter_map(|offset| {
                        let translations = self.lemmas.get(&(pos, *offset))?;
                        Some(DictSense {
                            definition: translations[0].clone(),
                            synonyms: translations.iter().skip(1).cloned().collect(),
                            examples: Vec::new(),
                        })
                    })
                    .collect();
                if senses.is_empty() {
                    return None;
                }
                Some(DictEntry {
                    lemma,
                    pos: Some(pos),
                    ipa_us: None,
                    senses,
                    source: self.id().into(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::{DictionaryRegistry, ejdict::EjDict};

    fn english_fixture() -> (tempfile::TempDir, Arc<WordNet>) {
        let dir = tempfile::Builder::new()
            .prefix("wordnet-ja-test")
            .tempdir()
            .unwrap();
        for (pos, index) in [
            (
                "noun",
                "defibrillation n 1 0 1 0 00698959\ndefibrillator n 1 0 1 0 03171635\n",
            ),
            ("verb", "defibrillate v 1 0 1 0 00698959\n"),
            ("adj", ""),
            ("adv", ""),
        ] {
            std::fs::write(dir.path().join(format!("index.{pos}")), index).unwrap();
        }
        let wordnet = Arc::new(WordNet::open(dir.path()).unwrap());
        (dir, wordnet)
    }

    #[test]
    fn matches_synset_and_pos_and_resolves_inflections() {
        let (_dir, english) = english_fixture();
        let input = "# Japanese Wordnet\n00698959-n\tjpn:lemma\t電気的除細動\n00698959-n\tjpn:lemma\t電気的除細動\n00698959-n\tjpn:lemma\t除細動\n00698959-v\tjpn:lemma\t除細動+する\n03171635-n\tjpn:lemma\t除細動機\n00698959-n\teng:def\t0\tEnglish definition\n";
        let dictionary = JapaneseWordNet::read(english, input.as_bytes()).unwrap();
        let entries = dictionary.lookup("DEFIBRILLATION,");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].lemma, "defibrillation");
        assert_eq!(entries[0].source, "wordnet-ja");
        assert_eq!(entries[0].senses[0].definition, "電気的除細動");
        assert_eq!(entries[0].senses[0].synonyms, ["除細動"]);
        assert_eq!(
            dictionary.lookup("defibrillate")[0].senses[0].definition,
            "除細動する"
        );
        assert_eq!(
            dictionary.lookup("defibrillators")[0].senses[0].definition,
            "除細動機"
        );
        assert!(dictionary.lookup("defiberlation").is_empty());
        let registry = DictionaryRegistry::new(vec![Arc::new(dictionary)]);
        let ruby = registry.ruby.lookup(&registry, "defibrillation").unwrap();
        assert_eq!(ruby.text.as_deref(), Some("電気的除細動"));
        assert_eq!(ruby.rank, 10001);
    }

    #[test]
    fn rejects_invalid_or_empty_japanese_data() {
        let (_dir, english) = english_fixture();
        for data in [
            "# empty\n",
            "bad-n\tjpn:lemma\t語\n",
            "00000001-x\tjpn:lemma\t語\n",
            "00000001-n\tjpn:lemma\t\n",
        ] {
            assert!(JapaneseWordNet::read(english.clone(), data.as_bytes()).is_err());
        }
    }

    fn require_bundled_dicts_from(flag: Option<&str>) -> bool {
        flag == Some("1")
    }

    fn require_bundled_dicts() -> bool {
        require_bundled_dicts_from(
            std::env::var("OVERHEAR_REQUIRE_BUNDLED_DICTS")
                .ok()
                .as_deref(),
        )
    }

    #[test]
    fn require_bundled_dicts_flag_matches_exact_one() {
        assert!(require_bundled_dicts_from(Some("1")));
        assert!(!require_bundled_dicts_from(Some("0")));
        assert!(!require_bundled_dicts_from(None));
    }

    #[test]
    fn bundled_dictionaries_translate_medical_terms_and_keep_ejdict_priority() {
        let english = match WordNet::from_env() {
            Ok(wn) => Arc::new(wn),
            Err(err) if require_bundled_dicts() => {
                panic!("OVERHEAR_REQUIRE_BUNDLED_DICTS=1 but WORDNET_DICT_DIR failed: {err}")
            }
            Err(_) => return,
        };
        let japanese = match JapaneseWordNet::from_env(english.clone()) {
            Ok(dict) => dict,
            Err(err) if require_bundled_dicts() => {
                panic!("OVERHEAR_REQUIRE_BUNDLED_DICTS=1 but WORDNET_JA_PATH failed: {err}")
            }
            Err(_) => return,
        };
        let ej = match EjDict::from_env() {
            Ok(dict) => Arc::new(dict),
            Err(err) if require_bundled_dicts() => {
                panic!("OVERHEAR_REQUIRE_BUNDLED_DICTS=1 but EJDICT_PATH failed: {err}")
            }
            Err(_) => return,
        };
        let registry = DictionaryRegistry::new(vec![ej.clone(), Arc::new(japanese), english]);
        for (word, expected) in [
            ("defibrillation", "電気的除細動"),
            ("defibrillator", "除細動機"),
            ("defibrillators", "除細動機"),
        ] {
            let ruby = registry.ruby.lookup(&registry, word).unwrap();
            assert_eq!(ruby.text.as_deref(), Some(expected), "{word}");
            assert_eq!(ruby.rank, 10001);
        }
        let ejdict = DictionaryRegistry::new(vec![ej]);
        for word in ["hear", "dog", "sceptical"] {
            assert_eq!(
                registry.ruby.lookup(&registry, word).unwrap().text,
                ejdict.ruby.lookup(&ejdict, word).unwrap().text
            );
        }
        assert_eq!(
            registry
                .ruby
                .lookup(&registry, "defiberlation")
                .unwrap()
                .text,
            None
        );
    }
}
