use strsim::normalized_damerau_levenshtein;

fn is_number_word(w: &str) -> bool {
    matches!(
        w,
        "zero"
            | "one"
            | "two"
            | "three"
            | "four"
            | "five"
            | "six"
            | "seven"
            | "eight"
            | "nine"
            | "ten"
            | "eleven"
            | "twelve"
            | "thirteen"
            | "fourteen"
            | "fifteen"
            | "sixteen"
            | "seventeen"
            | "eighteen"
            | "nineteen"
            | "twenty"
            | "thirty"
            | "forty"
            | "fifty"
            | "sixty"
            | "seventy"
            | "eighty"
            | "ninety"
            | "hundred"
            | "thousand"
            | "million"
            | "billion"
            | "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
            | "sixth"
            | "seventh"
            | "eighth"
            | "ninth"
            | "tenth"
    )
}

fn is_basic_stop_word(w: &str) -> bool {
    matches!(
        w,
        "a" | "about"
            | "above"
            | "across"
            | "after"
            | "again"
            | "against"
            | "all"
            | "almost"
            | "alone"
            | "along"
            | "already"
            | "also"
            | "although"
            | "always"
            | "am"
            | "among"
            | "an"
            | "and"
            | "another"
            | "any"
            | "anybody"
            | "anyone"
            | "anything"
            | "anywhere"
            | "are"
            | "area"
            | "arent"
            | "around"
            | "as"
            | "ask"
            | "asked"
            | "asking"
            | "asks"
            | "at"
            | "away"
            | "back"
            | "be"
            | "became"
            | "because"
            | "become"
            | "becomes"
            | "been"
            | "before"
            | "began"
            | "begin"
            | "behind"
            | "being"
            | "believe"
            | "below"
            | "best"
            | "better"
            | "between"
            | "big"
            | "both"
            | "bring"
            | "brings"
            | "brought"
            | "but"
            | "by"
            | "call"
            | "called"
            | "calling"
            | "calls"
            | "came"
            | "can"
            | "cannot"
            | "cant"
            | "case"
            | "cases"
            | "certain"
            | "change"
            | "changed"
            | "changes"
            | "clear"
            | "clearly"
            | "close"
            | "come"
            | "comes"
            | "coming"
            | "could"
            | "couldnt"
            | "day"
            | "days"
            | "did"
            | "didnt"
            | "differ"
            | "different"
            | "do"
            | "does"
            | "doesnt"
            | "doing"
            | "done"
            | "dont"
            | "down"
            | "draw"
            | "drawing"
            | "drawn"
            | "draws"
            | "dream"
            | "dreamed"
            | "dreaming"
            | "dreams"
            | "dreamt"
            | "drew"
            | "drink"
            | "drinking"
            | "drinks"
            | "drank"
            | "drive"
            | "driven"
            | "driver"
            | "drivers"
            | "drives"
            | "driving"
            | "drop"
            | "dropped"
            | "dropping"
            | "drops"
            | "drove"
            | "drunk"
            | "dry"
            | "dried"
            | "dries"
            | "drying"
            | "during"
            | "each"
            | "early"
            | "end"
            | "ended"
            | "enough"
            | "even"
            | "ever"
            | "every"
            | "everybody"
            | "everyone"
            | "everything"
            | "everywhere"
            | "fact"
            | "far"
            | "feel"
            | "few"
            | "find"
            | "first"
            | "five"
            | "for"
            | "form"
            | "four"
            | "from"
            | "full"
            | "further"
            | "gave"
            | "general"
            | "get"
            | "gets"
            | "getting"
            | "give"
            | "given"
            | "gives"
            | "giving"
            | "go"
            | "goes"
            | "going"
            | "gone"
            | "good"
            | "got"
            | "great"
            | "group"
            | "had"
            | "hadnt"
            | "has"
            | "hasnt"
            | "have"
            | "havent"
            | "having"
            | "he"
            | "help"
            | "helped"
            | "her"
            | "here"
            | "heres"
            | "hers"
            | "herself"
            | "hes"
            | "high"
            | "higher"
            | "highest"
            | "him"
            | "himself"
            | "his"
            | "hold"
            | "home"
            | "how"
            | "hows"
            | "however"
            | "i"
            | "id"
            | "if"
            | "ill"
            | "im"
            | "important"
            | "in"
            | "into"
            | "is"
            | "isnt"
            | "it"
            | "its"
            | "itself"
            | "ive"
            | "just"
            | "keep"
            | "keeps"
            | "kept"
            | "kind"
            | "knew"
            | "know"
            | "known"
            | "knows"
            | "large"
            | "last"
            | "late"
            | "later"
            | "least"
            | "leave"
            | "leaves"
            | "left"
            | "less"
            | "let"
            | "lets"
            | "like"
            | "likely"
            | "line"
            | "little"
            | "long"
            | "longer"
            | "look"
            | "looked"
            | "looking"
            | "looks"
            | "made"
            | "make"
            | "makes"
            | "making"
            | "man"
            | "many"
            | "may"
            | "maybe"
            | "me"
            | "mean"
            | "means"
            | "meant"
            | "men"
            | "might"
            | "more"
            | "most"
            | "mostly"
            | "move"
            | "moved"
            | "mr"
            | "mrs"
            | "much"
            | "must"
            | "my"
            | "myself"
            | "name"
            | "near"
            | "need"
            | "needed"
            | "needs"
            | "never"
            | "new"
            | "next"
            | "no"
            | "nobody"
            | "none"
            | "noone"
            | "nor"
            | "not"
            | "nothing"
            | "now"
            | "number"
            | "of"
            | "off"
            | "often"
            | "old"
            | "on"
            | "once"
            | "one"
            | "only"
            | "open"
            | "or"
            | "order"
            | "other"
            | "others"
            | "our"
            | "ours"
            | "ourselves"
            | "out"
            | "over"
            | "own"
            | "part"
            | "people"
            | "per"
            | "place"
            | "point"
            | "possible"
            | "present"
            | "problem"
            | "problems"
            | "put"
            | "puts"
            | "quite"
            | "rather"
            | "read"
            | "real"
            | "really"
            | "right"
            | "room"
            | "said"
            | "same"
            | "saw"
            | "say"
            | "saying"
            | "says"
            | "second"
            | "see"
            | "seem"
            | "seemed"
            | "seeming"
            | "seems"
            | "seen"
            | "sees"
            | "several"
            | "shall"
            | "she"
            | "shes"
            | "should"
            | "shouldnt"
            | "show"
            | "showed"
            | "shown"
            | "shows"
            | "side"
            | "since"
            | "six"
            | "small"
            | "so"
            | "solve"
            | "solved"
            | "some"
            | "somebody"
            | "someone"
            | "something"
            | "somewhere"
            | "state"
            | "states"
            | "still"
            | "such"
            | "sure"
            | "take"
            | "taken"
            | "takes"
            | "taking"
            | "tell"
            | "telling"
            | "tells"
            | "test"
            | "tested"
            | "testing"
            | "than"
            | "that"
            | "thats"
            | "the"
            | "their"
            | "theirs"
            | "them"
            | "themselves"
            | "then"
            | "there"
            | "theres"
            | "therefore"
            | "these"
            | "they"
            | "theyd"
            | "theyll"
            | "theyre"
            | "theyve"
            | "thing"
            | "things"
            | "think"
            | "thinking"
            | "thinks"
            | "this"
            | "those"
            | "though"
            | "thought"
            | "three"
            | "through"
            | "thus"
            | "time"
            | "to"
            | "today"
            | "together"
            | "told"
            | "too"
            | "took"
            | "toward"
            | "turn"
            | "turned"
            | "two"
            | "under"
            | "until"
            | "up"
            | "upon"
            | "us"
            | "use"
            | "used"
            | "uses"
            | "using"
            | "very"
            | "want"
            | "wanted"
            | "wants"
            | "was"
            | "wasnt"
            | "way"
            | "ways"
            | "we"
            | "well"
            | "went"
            | "were"
            | "werent"
            | "what"
            | "whats"
            | "when"
            | "where"
            | "wheres"
            | "whether"
            | "which"
            | "while"
            | "who"
            | "whole"
            | "whom"
            | "whose"
            | "why"
            | "will"
            | "with"
            | "within"
            | "without"
            | "won"
            | "wont"
            | "work"
            | "worked"
            | "working"
            | "works"
            | "would"
            | "wouldnt"
            | "year"
            | "years"
            | "yes"
            | "yet"
            | "you"
            | "youd"
            | "youll"
            | "young"
            | "your"
            | "youre"
            | "yours"
            | "yourself"
            | "yourselves"
            | "youve"
    )
}

/// Returns true if a lowercase ASCII word is a common English functional/stop word
/// or a standard number word that fuzzy matching must never hijack.
pub fn is_common_word(word: &str) -> bool {
    let check = |w: &str| is_number_word(w) || is_basic_stop_word(w);
    if check(word) {
        return true;
    }
    if word.contains('\'') || word.contains('’') {
        let stripped: String = word.chars().filter(|c| *c != '\'' && *c != '’').collect();
        return check(&stripped);
    }
    false
}

/// Splits a word into `(leading_punct, core, trailing_punct)`.
/// Correctly and safely handles Unicode character boundaries.
fn split_word_punct(word: &str) -> (&str, &str, &str) {
    let mut first_alnum = None;
    let mut last_alnum_end = 0;

    for (idx, ch) in word.char_indices() {
        if ch.is_alphanumeric() {
            if first_alnum.is_none() {
                first_alnum = Some(idx);
            }
            last_alnum_end = idx + ch.len_utf8();
        }
    }

    match first_alnum {
        Some(start) => (
            &word[..start],
            &word[start..last_alnum_end],
            &word[last_alnum_end..],
        ),
        None => (word, "", ""),
    }
}

/// Personal vocabulary dictionary for exact and high-confidence fuzzy corrections of domain terms.
#[derive(Debug, Clone, Default)]
pub struct VoiceDictionary {
    terms: Vec<String>,
}

impl VoiceDictionary {
    /// Create a new dictionary from a list of terms.
    pub fn new(terms: Vec<String>) -> Self {
        Self { terms }
    }

    /// Parse comma-separated dictionary terms (e.g. "Nite, PostgreSQL, Kubernetes, API").
    pub fn from_csv(csv: &str) -> Self {
        let terms: Vec<String> = csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        Self::new(terms)
    }

    /// Return all configured dictionary terms.
    pub fn terms(&self) -> &[String] {
        &self.terms
    }

    /// Check if dictionary has zero entries.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Apply dictionary corrections to input text.
    pub fn apply(&self, text: &str) -> String {
        if self.terms.is_empty() || text.is_empty() {
            return text.to_string();
        }

        let words: Vec<&str> = text.split_whitespace().collect();
        let mut corrected_words = Vec::with_capacity(words.len());

        let mut i = 0;
        while i < words.len() {
            let (lead1, core1, trail1) = split_word_punct(words[i]);

            // Attempt 2-word sliding window match if there is a consecutive word without internal punctuation
            if i + 1 < words.len() && trail1.is_empty() {
                let (lead2, core2, trail2) = split_word_punct(words[i + 1]);
                if lead2.is_empty() && !core1.is_empty() && !core2.is_empty() {
                    let core1_lower = core1.to_lowercase();
                    let core2_lower = core2.to_lowercase();
                    let combined_concat = format!("{core1_lower}{core2_lower}");
                    let combined_spaced = format!("{core1_lower} {core2_lower}");

                    let mut matched_2word: Option<&str> = None;

                    // 1. Exact match against multi-word or compound terms
                    for term in &self.terms {
                        let term_lower = term.to_lowercase();
                        if combined_concat == term_lower || combined_spaced == term_lower {
                            matched_2word = Some(term);
                            break;
                        }
                    }

                    // 2. High-confidence fuzzy match on concatenated compound
                    if matched_2word.is_none() && !is_common_word(&combined_concat) {
                        for term in &self.terms {
                            if !term.contains(' ') {
                                let term_lower = term.to_lowercase();
                                let score =
                                    normalized_damerau_levenshtein(&combined_concat, &term_lower);
                                if score >= 0.85 {
                                    matched_2word = Some(term);
                                    break;
                                }
                            }
                        }
                    }

                    if let Some(matched) = matched_2word {
                        corrected_words.push(format!("{lead1}{matched}{trail2}"));
                        i += 2;
                        continue;
                    }
                }
            }

            // Single word processing
            if core1.is_empty() {
                corrected_words.push(words[i].to_string());
                i += 1;
                continue;
            }

            let core_lower = core1.to_lowercase();
            let allow_fuzzy = !is_common_word(&core_lower);
            let mut best_match: Option<&str> = None;
            let mut best_score = 0.0;

            for term in &self.terms {
                let term_lower = term.to_lowercase();
                if core_lower == term_lower {
                    best_match = Some(term);
                    break;
                }

                if allow_fuzzy {
                    let score = normalized_damerau_levenshtein(&core_lower, &term_lower);
                    if score >= 0.85 && score > best_score {
                        best_score = score;
                        best_match = Some(term);
                    }
                }
            }

            if let Some(matched) = best_match {
                corrected_words.push(format!("{lead1}{matched}{trail1}"));
            } else {
                corrected_words.push(words[i].to_string());
            }

            i += 1;
        }

        corrected_words.join(" ")
    }
}

/// Combines personal dictionary terms and active Voice Trigger phrases into a
/// `/`-separated hotwords string for decoder biasing, capped at 100 items with
/// dictionary terms taking precedence.
pub fn build_hotwords_payload(
    dict: &VoiceDictionary,
    trigger_phrases: &[impl AsRef<str>],
) -> Option<String> {
    const HOTWORDS_CAP: usize = 100;
    let mut collected: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // 1. Personal dictionary first (highest priority)
    for term in dict.terms() {
        let trimmed = term.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            collected.push(trimmed.to_string());
            if collected.len() >= HOTWORDS_CAP {
                break;
            }
        }
    }

    // 2. Voice triggers second
    if collected.len() < HOTWORDS_CAP {
        for trigger in trigger_phrases {
            let trimmed = trigger.as_ref().trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
                collected.push(trimmed.to_string());
                if collected.len() >= HOTWORDS_CAP {
                    break;
                }
            }
        }
    }

    if collected.is_empty() {
        None
    } else {
        Some(collected.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dictionary_exact_and_fuzzy_matches() {
        let dict = VoiceDictionary::from_csv("Nite, PostgreSQL, Kubernetes, API");

        // Exact case correction
        let res = dict.apply("welcome to nite today");
        assert_eq!(res, "welcome to Nite today");

        // Punctuation preservation
        let res_punct = dict.apply("use nite, right now.");
        assert_eq!(res_punct, "use Nite, right now.");

        // Fuzzy typo correction
        let res_fuzzy = dict.apply("deploy to kubernets cluster");
        assert_eq!(res_fuzzy, "deploy to Kubernetes cluster");

        // Non-matching words untouched
        let res_untouched = dict.apply("hello world");
        assert_eq!(res_untouched, "hello world");
    }

    #[test]
    fn test_dictionary_unicode_punctuation() {
        let dict = VoiceDictionary::from_csv("Nite");
        // Em-dash is 3 UTF-8 bytes: —
        let res = dict.apply("—nite—");
        assert_eq!(res, "—Nite—");

        // Smart quotes: “nite”
        let res_quotes = dict.apply("“nite”");
        assert_eq!(res_quotes, "“Nite”");
    }

    #[test]
    fn test_dictionary_preserves_english_words_and_numbers() {
        let dict = VoiceDictionary::from_csv("Tether, Nite, Kubernetes, API");

        // Real numbers and common English words must NEVER be mutated
        assert_eq!(dict.apply("thirty two"), "thirty two");
        assert_eq!(
            dict.apply("I'm testing whether this works"),
            "I'm testing whether this works"
        );
        assert_eq!(
            dict.apply("How can I solve this problem"),
            "How can I solve this problem"
        );
        assert_eq!(
            dict.apply("Is there anything we can do"),
            "Is there anything we can do"
        );
        assert_eq!(
            dict.apply("more accurate than one word"),
            "more accurate than one word"
        );

        // Domain terms with proper casing are applied accurately
        assert_eq!(
            dict.apply("nite is a text expander"),
            "Nite is a text expander"
        );
        assert_eq!(
            dict.apply("connect to kubernets via api"),
            "connect to Kubernetes via API"
        );
    }

    #[test]
    fn test_dictionary_exact_fuzzy_and_preserves_common_and_soundalike_words() {
        let dict = VoiceDictionary::from_csv("Torine, Kubernetes, FastConformer");

        // Exact casing and 2-word exact/fuzzy compound matches still apply
        assert_eq!(dict.apply("run torine now"), "run Torine now");
        assert_eq!(
            dict.apply("deploy fast conformer today"),
            "deploy FastConformer today"
        );
        assert_eq!(
            dict.apply("deploy to kubernets cluster"),
            "deploy to Kubernetes cluster"
        );

        // Standard English words and non-exact sound-alikes must NEVER be hijacked
        // without an offline English lexicon
        assert_eq!(dict.apply("I took a train today"), "I took a train today");
        assert_eq!(dict.apply("drain the water"), "drain the water");
        assert_eq!(dict.apply("the page was torn"), "the page was torn");
        assert_eq!(dict.apply("a thorn in the side"), "a thorn in the side");
        assert_eq!(dict.apply("rough terrain ahead"), "rough terrain ahead");
        assert_eq!(dict.apply("thirty two"), "thirty two");
        assert_eq!(dict.apply("run torrent now"), "run torrent now");
        assert_eq!(dict.apply("I want to earn money"), "I want to earn money");
        assert_eq!(dict.apply("cast iron skillet"), "cast iron skillet");
        assert_eq!(
            dict.apply("Dorin is waiting at the train station"),
            "Dorin is waiting at the train station"
        );
    }

    #[test]
    fn test_build_hotwords_payload_aggregation_and_capping() {
        let dict = VoiceDictionary::from_csv("Nite, Kubernetes, API, movies folder");
        let triggers = vec!["movies folder".to_string(), "open terminal".to_string()];

        let payload = build_hotwords_payload(&dict, &triggers).expect("payload must be some");
        let parts: Vec<&str> = payload.split('/').collect();

        // Dictionary terms come first: "Nite", "Kubernetes", "API", "movies folder"
        assert_eq!(parts[0], "Nite");
        assert_eq!(parts[1], "Kubernetes");
        assert_eq!(parts[2], "API");
        assert_eq!(parts[3], "movies folder");
        // "movies folder" trigger was deduplicated; "open terminal" appended
        assert_eq!(parts[4], "open terminal");
        assert_eq!(parts.len(), 5);

        // Test 100-phrase cap with dictionary prioritized
        let many_triggers: Vec<String> = (0..60).map(|i| format!("trigger {i}")).collect();
        let many_dict_terms: String = (0..60)
            .map(|i| format!("term {i}"))
            .collect::<Vec<_>>()
            .join(",");
        let big_dict = VoiceDictionary::from_csv(&many_dict_terms);

        let capped_payload = build_hotwords_payload(&big_dict, &many_triggers).unwrap();
        let capped_parts: Vec<&str> = capped_payload.split('/').collect();
        assert_eq!(capped_parts.len(), 100);
        // All 60 dictionary terms must be present at the front
        for (i, part) in capped_parts.iter().enumerate().take(60) {
            assert_eq!(*part, format!("term {i}"));
        }
        // Remaining 40 slots filled by triggers
        assert_eq!(capped_parts[60], "trigger 0");
        assert_eq!(capped_parts[99], "trigger 39");
    }

    #[test]
    fn test_hotwords_dict_first_and_higher_cap() {
        let dict = VoiceDictionary::from_csv("Nite, PostgreSQL");
        let payload = build_hotwords_payload(&dict, &["open terminal"]).unwrap();
        let first = payload.split('/').next().unwrap();
        assert!(
            first == "Nite" || first == "PostgreSQL",
            "dict term must lead, got: {payload}"
        );
        assert!(payload.contains("open terminal"));

        let many_terms: Vec<String> = (0..60).map(|i| format!("customword{i:03}")).collect();
        let big_csv = many_terms.join(", ");
        let big_dict = VoiceDictionary::from_csv(&big_csv);
        let big_triggers: Vec<String> = (0..60).map(|i| format!("trigger phrase {i}")).collect();
        let big_payload = build_hotwords_payload(&big_dict, &big_triggers).unwrap();
        assert_eq!(big_payload.split('/').count(), 100);
        assert!(big_payload.starts_with("customword000"));
    }

    #[test]
    fn test_build_hotwords_payload_empty() {
        let empty_dict = VoiceDictionary::from_csv("");
        let no_triggers: Vec<String> = Vec::new();
        assert_eq!(build_hotwords_payload(&empty_dict, &no_triggers), None);
    }
}
