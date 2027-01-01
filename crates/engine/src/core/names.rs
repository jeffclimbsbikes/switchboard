//! Session names are one spoken word.

use std::collections::BTreeSet;
use std::sync::LazyLock;

const WORDS: &str = "otter badger falcon heron lynx moose panda koala gecko bison robin finch wren raven tiger zebra
llama lemur newt seal whale shark crab squid trout salmon beaver ferret marmot walrus parrot puffin toucan
condor osprey magpie sparrow swallow pelican cobra iguana turtle rabbit hamster donkey camel yak eagle goose
penguin dolphin gopher jaguar cougar coyote weasel mongoose gazelle antelope buffalo cheetah leopard panther
maple cedar birch aspen willow spruce hazel alder elm oak juniper cypress sequoia redwood walnut chestnut
poplar laurel magnolia hickory linden sycamore olive acacia banyan mango cherry apple peach plum lemon lime
orange fig river canyon meadow harbor glacier summit valley prairie island lagoon desert forest thunder
breeze ember frost comet orbit nebula aurora cosmos quartz copper silver amber coral indigo scarlet violet
saffron cobalt crimson ivory jade onyx pebble marble granite cinder flint topaz ruby opal pepper ginger
cinnamon basil mint sage thyme clover daisy tulip orchid lotus poppy jasmine lily";

static SESSION_WORDS: LazyLock<Vec<&str>> = LazyLock::new(|| {
    WORDS
        .split_whitespace()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
});

pub fn pick_name(used: &BTreeSet<String>) -> String {
    let free: Vec<&str> = SESSION_WORDS
        .iter()
        .copied()
        .filter(|word| !used.contains(*word))
        .collect();
    if !free.is_empty() {
        return free[rand::random_range(..free.len())].to_owned();
    }
    let word = SESSION_WORDS[rand::random_range(..SESSION_WORDS.len())];
    (2u64..)
        .map(|n| format!("{word}{n}"))
        .find(|name| !used.contains(name))
        .unwrap_or_else(|| word.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_short_lowercase_and_many() {
        assert!(SESSION_WORDS.len() >= 150);
        for word in SESSION_WORDS.iter() {
            assert!(word.bytes().all(|b| b.is_ascii_lowercase()), "{word}");
            assert!((3..=9).contains(&word.len()), "{word}");
        }
    }

    #[test]
    fn never_reuses_a_name_and_numbers_them_once_the_words_run_out() {
        let mut used = BTreeSet::new();
        for _ in 0..SESSION_WORDS.len() {
            assert!(used.insert(pick_name(&used)));
        }
        for _ in 0..50 {
            let name = pick_name(&used);
            assert!(name.ends_with(|c: char| c.is_ascii_digit()), "{name}");
            assert!(used.insert(name));
        }
    }
}
