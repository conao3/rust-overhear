//! English-English dictionary reading WordNet 3.0 `dict/` files directly.
//!
//! Uses the `dict/` directory from `WORDNET_DICT_DIR` (provided by `nixpkgs.wordnet`
//! in Nix builds and devShells). Loads headword indices (~150k lemmas) into memory
//! at startup and seeks into `data.<pos>` files on demand for synset definitions.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use super::{DictEntry, DictSense, Dictionary, Pos};

fn pos_suffix(pos: Pos) -> &'static str {
    match pos {
        Pos::Noun => "noun",
        Pos::Verb => "verb",
        Pos::Adjective => "adj",
        Pos::Adverb => "adv",
    }
}

/// Suffix detachment `(suffix, replacement)` rules used by WordNet `morphy`.
fn detachment_rules(pos: Pos) -> &'static [(&'static str, &'static str)] {
    match pos {
        Pos::Noun => &[
            ("ses", "s"),
            ("xes", "x"),
            ("zes", "z"),
            ("ches", "ch"),
            ("shes", "sh"),
            ("men", "man"),
            ("ies", "y"),
            ("s", ""),
        ],
        Pos::Verb => &[
            ("ies", "y"),
            ("es", "e"),
            ("es", ""),
            ("ed", "e"),
            ("ed", ""),
            ("ing", "e"),
            ("ing", ""),
            ("s", ""),
        ],
        Pos::Adjective => &[("er", ""), ("est", ""), ("er", "e"), ("est", "e")],
        Pos::Adverb => &[],
    }
}

struct PosData {
    /// Headword lemma -> byte offsets of matching synsets in `data.<pos>`.
    index: HashMap<String, Vec<u64>>,
    /// Irregular inflected form -> base lemma list from `<pos>.exc`.
    exceptions: HashMap<String, Vec<String>>,
    data_path: PathBuf,
}

pub struct WordNet {
    by_pos: HashMap<Pos, PosData>,
}

impl WordNet {
    pub fn from_env() -> Result<Self> {
        let dir = std::env::var("WORDNET_DICT_DIR")
            .context("WORDNET_DICT_DIR is not set (run inside nix develop)")?;
        Self::open(dir)
    }

    pub fn open(dict_dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dict_dir.as_ref();
        if !dir.join("index.noun").exists() {
            return Err(anyhow!(
                "WordNet dict directory not found: {}",
                dir.display()
            ));
        }

        let mut by_pos = HashMap::new();
        for pos in Pos::all() {
            let suffix = pos_suffix(pos);
            let index = load_index(&dir.join(format!("index.{suffix}")))
                .with_context(|| format!("failed to load index.{suffix}"))?;
            let exceptions =
                load_exceptions(&dir.join(format!("{suffix}.exc"))).unwrap_or_default();
            by_pos.insert(
                pos,
                PosData {
                    index,
                    exceptions,
                    data_path: dir.join(format!("data.{suffix}")),
                },
            );
        }

        let total: usize = by_pos.values().map(|p| p.index.len()).sum();
        tracing::info!(lemmas = total, dir = %dir.display(), "loaded WordNet");
        Ok(Self { by_pos })
    }

    /// Resolve inflections via `morphy` and return matching lemmas present in the index.
    fn morphy(&self, word: &str, pos: Pos) -> Vec<String> {
        let Some(data) = self.by_pos.get(&pos) else {
            return Vec::new();
        };
        let word = word.to_lowercase();
        let mut out: Vec<String> = Vec::new();

        // Exception tables take precedence over suffix detachment rules.
        if let Some(bases) = data.exceptions.get(&word) {
            for base in bases {
                if data.index.contains_key(base) && !out.contains(base) {
                    out.push(base.clone());
                }
            }
        }
        if data.index.contains_key(&word) && !out.contains(&word) {
            out.push(word.clone());
        }
        for (suffix, replacement) in detachment_rules(pos) {
            if let Some(stem) = word.strip_suffix(suffix) {
                let candidate = format!("{stem}{replacement}");
                if !candidate.is_empty()
                    && data.index.contains_key(&candidate)
                    && !out.contains(&candidate)
                {
                    out.push(candidate);
                }
            }
        }
        out
    }

    fn senses_for(&self, pos: Pos, lemma: &str) -> Vec<DictSense> {
        let Some(data) = self.by_pos.get(&pos) else {
            return Vec::new();
        };
        let Some(offsets) = data.index.get(lemma) else {
            return Vec::new();
        };
        let Ok(file) = File::open(&data.data_path) else {
            return Vec::new();
        };
        let mut reader = BufReader::new(file);
        offsets
            .iter()
            .filter_map(|offset| read_synset(&mut reader, *offset, lemma))
            .collect()
    }

    pub(super) fn lookup_lemmas(&self, surface: &str) -> Vec<(String, Pos)> {
        let cleaned = super::normalize_surface(surface);
        if cleaned.is_empty() {
            return Vec::new();
        }
        Pos::all()
            .into_iter()
            .flat_map(|pos| {
                self.morphy(&cleaned, pos)
                    .into_iter()
                    .map(move |lemma| (lemma, pos))
            })
            .collect()
    }

    pub(super) fn offsets(&self, pos: Pos, lemma: &str) -> &[u64] {
        self.by_pos
            .get(&pos)
            .and_then(|data| data.index.get(lemma))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

impl Dictionary for WordNet {
    fn id(&self) -> &'static str {
        "wordnet"
    }

    fn display_name(&self) -> &str {
        "WordNet 3.0 (English)"
    }

    fn lookup(&self, surface: &str) -> Vec<DictEntry> {
        let mut entries = Vec::new();
        for (lemma, pos) in self.lookup_lemmas(surface) {
            let senses = self.senses_for(pos, &lemma);
            if !senses.is_empty() {
                entries.push(DictEntry {
                    lemma,
                    pos: Some(pos),
                    ipa_us: None,
                    senses,
                    source: "wordnet".to_string(),
                });
            }
        }
        entries
    }
}

/// Parse a WordNet `index.<pos>` file.
///
/// Format: `lemma pos synset_cnt p_cnt [ptr_symbol...] sense_cnt tagsense_cnt offset...`
fn load_index(path: &Path) -> Result<HashMap<String, Vec<u64>>> {
    let file = File::open(path)?;
    let mut map = HashMap::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        // Leading license header lines begin with two spaces.
        if line.starts_with("  ") || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 6 {
            continue;
        }
        let lemma = fields[0].to_string();
        let Ok(synset_cnt) = fields[2].parse::<usize>() else {
            continue;
        };
        let Ok(p_cnt) = fields[3].parse::<usize>() else {
            continue;
        };
        // Skip `p_cnt` pointer symbols plus `sense_cnt` and `tagsense_cnt` to reach byte offsets.
        let offsets_at = 4 + p_cnt + 2;
        if fields.len() < offsets_at + synset_cnt {
            continue;
        }
        let offsets: Vec<u64> = fields[offsets_at..offsets_at + synset_cnt]
            .iter()
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        map.insert(lemma, offsets);
    }
    Ok(map)
}

/// Parse a WordNet `<pos>.exc` exception file (`inflected base [base...]`).
fn load_exceptions(path: &Path) -> Result<HashMap<String, Vec<String>>> {
    let file = File::open(path)?;
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        let mut fields = line.split_whitespace();
        let Some(inflected) = fields.next() else {
            continue;
        };
        let bases: Vec<String> = fields.map(str::to_string).collect();
        if !bases.is_empty() {
            map.insert(inflected.to_string(), bases);
        }
    }
    Ok(map)
}

/// Read a single synset record at `offset` from `data.<pos>`.
///
/// Format: `offset lex_filenum ss_type w_cnt(hex) word lex_id ... | gloss`
fn split_gloss(gloss: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (idx, ch) in gloss.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&gloss[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&gloss[start..]);
    parts
}

fn read_synset(reader: &mut BufReader<File>, offset: u64, self_lemma: &str) -> Option<DictSense> {
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut line = String::new();
    let read = reader.read_line(&mut line).ok()?;
    if read == 0 {
        return None;
    }
    let line = line.trim_end_matches(&['\r', '\n'][..]);

    let (left, gloss) = line.split_once('|')?;
    let fields: Vec<&str> = left.split_whitespace().collect();
    if fields.len() < 4 {
        return None;
    }
    let w_cnt = usize::from_str_radix(fields[3], 16).ok()?;

    let mut synonyms = Vec::new();
    for i in 0..w_cnt {
        let at = 4 + i * 2;
        if at >= fields.len() {
            break;
        }
        // WordNet encodes spaces as `_` and appends syntactic markers like `(a)` to adjectives.
        let word = fields[at]
            .replace('_', " ")
            .split('(')
            .next()
            .unwrap_or_default()
            .to_string();
        if !word.is_empty() && !word.eq_ignore_ascii_case(self_lemma) {
            synonyms.push(word);
        }
    }

    // Gloss format: `definition; definition; "example"; "example"`.
    let mut definition = Vec::new();
    let mut examples = Vec::new();
    for part in split_gloss(gloss) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if part.starts_with('"') {
            examples.push(part.trim_matches('"').trim().to_string());
        } else {
            definition.push(part.to_string());
        }
    }

    Some(DictSense {
        definition: definition.join("; "),
        synonyms,
        examples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn require_bundled_dicts() -> bool {
        std::env::var("OVERHEAR_REQUIRE_BUNDLED_DICTS").as_deref() == Ok("1")
    }

    fn wordnet() -> Option<WordNet> {
        match WordNet::from_env() {
            Ok(wn) => Some(wn),
            Err(err) if require_bundled_dicts() => {
                panic!("OVERHEAR_REQUIRE_BUNDLED_DICTS=1 but WORDNET_DICT_DIR failed: {err}")
            }
            Err(_) => None,
        }
    }

    #[test]
    fn parses_self_contained_fixture_with_long_gloss_and_semicolons() {
        let dir = tempfile::TempDir::new().unwrap();
        let long_pad = "a".repeat(9_000);
        let data_line = format!(
            "00000000 00 n 02 dog 0 hound 0 000 | domesticated canine; \"one; two\"; {long_pad}\n"
        );
        std::fs::write(dir.path().join("data.noun"), &data_line).unwrap();
        std::fs::write(dir.path().join("index.noun"), "dog n 1 0 1 1 00000000\n").unwrap();
        for suffix in ["verb", "adj", "adv"] {
            std::fs::write(dir.path().join(format!("index.{suffix}")), "").unwrap();
            std::fs::write(dir.path().join(format!("data.{suffix}")), "").unwrap();
        }
        let wn = WordNet::open(dir.path()).unwrap();
        let entries = wn.lookup("dog");
        assert_eq!(entries.len(), 1);
        let sense = &entries[0].senses[0];
        assert!(sense.definition.contains("domesticated canine"));
        assert!(sense.definition.contains(&long_pad));
        assert_eq!(sense.examples, vec!["one; two"]);
        assert_eq!(sense.synonyms, vec!["hound"]);
    }

    #[test]
    fn looks_up_a_plain_noun() {
        let Some(wn) = wordnet() else {
            eprintln!("WORDNET_DICT_DIR is not set; skipping");
            return;
        };
        let entries = wn.lookup("dog");
        assert!(!entries.is_empty(), "dog was not found");
        let noun = entries.iter().find(|e| e.pos == Some(Pos::Noun)).unwrap();
        assert_eq!(noun.lemma, "dog");
        assert!(noun.senses[0].definition.contains("domesticated"));
    }

    #[test]
    fn resolves_inflections() {
        let Some(wn) = wordnet() else { return };
        // Resolves regular plurals, past tense verbs, and irregular exception entries.
        assert_eq!(wn.lookup("dogs")[0].lemma, "dog");
        assert!(wn.lookup("running").iter().any(|e| e.lemma == "run"));
        assert!(wn.lookup("children").iter().any(|e| e.lemma == "child"));
    }

    #[test]
    fn strips_punctuation_and_possessive() {
        let Some(wn) = wordnet() else { return };
        // Subtitle tokens carry attached punctuation such as `"WELL,"`.
        assert!(wn.lookup("DOG,").iter().any(|e| e.lemma == "dog"));
        assert!(wn.lookup("dog's").iter().any(|e| e.lemma == "dog"));
    }

    #[test]
    fn unknown_word_returns_empty() {
        let Some(wn) = wordnet() else { return };
        assert!(wn.lookup("zzzqqxyz").is_empty());
    }
}
