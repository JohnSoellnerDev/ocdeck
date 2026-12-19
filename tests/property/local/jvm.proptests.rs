use proptest::prelude::*;

use super::*;

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/local/jvm.txt"))]

    /// Words written for `JAVA_TOOL_OPTIONS` read back as the same words. The JVM reads quotes
    /// there the way `split_words` does, as long as there is no backslash.
    #[test]
    fn quoted_words_read_back_the_same(words in prop::collection::vec("[^\\\\]{1,12}", 1..5)) {
        let quoted: Option<Vec<String>> = words.iter().map(|w| quote_word(w)).collect();
        if let Some(quoted) = quoted {
            prop_assert_eq!(split_words(&quoted.join(" ")), words);
        }
    }

    #[test]
    fn any_command_line_can_be_split(s in any::<String>()) {
        let _ = split_words(&s);
    }
}
