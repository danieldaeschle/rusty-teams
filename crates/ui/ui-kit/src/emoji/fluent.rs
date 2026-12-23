//! Fluent Emoji 3D pictures for the emoji Teams has no picture of its own for, from
//! `microsoft/fluentui-emoji` (MIT; source and licence in `crates/app/assets/fluent-emoji`).
//! Message text draws them where it would otherwise fall back to the color emoji font.

/// Asset path prefix the app's asset source serves these pictures under.
pub const PREFIX: &str = "fluent-emoji/";

macro_rules! picture {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!(
                "../../../../app/assets/fluent-emoji/",
                $name,
                ".png"
            )) as &[u8],
        )
    };
}

/// File stem (code points in hex joined by `-`, without U+FE0F) and PNG bytes, sorted by stem.
static PICTURES: &[(&str, &[u8])] = &[
    picture!("1f38c"),
    picture!("1f3c1"),
    picture!("1f3c3-200d-2640-200d-27a1"),
    picture!("1f3c3-200d-2642-200d-27a1"),
    picture!("1f3e9"),
    picture!("1f3f3"),
    picture!("1f3f3-200d-1f308"),
    picture!("1f3f3-200d-26a7"),
    picture!("1f3f4"),
    picture!("1f3f4-200d-2620"),
    picture!("1f431"),
    picture!("1f468-200d-1f9af-200d-27a1"),
    picture!("1f468-200d-1f9bc-200d-27a1"),
    picture!("1f468-200d-1f9bd-200d-27a1"),
    picture!("1f469-200d-1f37c"),
    picture!("1f469-200d-1f9af-200d-27a1"),
    picture!("1f469-200d-1f9bc-200d-27a1"),
    picture!("1f469-200d-1f9bd-200d-27a1"),
    picture!("1f46f"),
    picture!("1f46f-200d-2640"),
    picture!("1f46f-200d-2642"),
    picture!("1f595"),
    picture!("1f600"),
    picture!("1f61f"),
    picture!("1f623"),
    picture!("1f633"),
    picture!("1f638"),
    picture!("1f6a9"),
    picture!("1f6b5"),
    picture!("1f6b6"),
    picture!("1f6b6-200d-2640-200d-27a1"),
    picture!("1f6b6-200d-2642-200d-27a1"),
    picture!("1f93c"),
    picture!("1f93c-200d-2640"),
    picture!("1f93c-200d-2642"),
    picture!("1f93d"),
    picture!("1f93e"),
    picture!("1f974"),
    picture!("1f9ce"),
    picture!("1f9ce-200d-2640-200d-27a1"),
    picture!("1f9ce-200d-2642-200d-27a1"),
    picture!("1f9d1-200d-1f9af-200d-27a1"),
    picture!("1f9d1-200d-1f9bc"),
    picture!("1f9d1-200d-1f9bd"),
    picture!("1f9d9"),
    picture!("1f9f7"),
    picture!("23f3"),
];

/// The stem an emoji's picture is stored under.
fn stem(glyph: &str) -> String {
    glyph
        .chars()
        .filter(|c| *c != '\u{fe0f}')
        .map(|c| format!("{:x}", c as u32))
        .collect::<Vec<_>>()
        .join("-")
}

/// The asset path of `glyph`'s Fluent picture, if there is one.
pub fn picture_path(glyph: &str) -> Option<String> {
    let stem = stem(glyph);
    PICTURES
        .binary_search_by(|(name, _)| (*name).cmp(stem.as_str()))
        .ok()
        .map(|_| format!("{PREFIX}{stem}.png"))
}

/// The PNG bytes behind an asset path from [`picture_path`].
pub fn picture_bytes(path: &str) -> Option<&'static [u8]> {
    let stem = path.strip_prefix(PREFIX)?.strip_suffix(".png")?;
    PICTURES
        .binary_search_by(|(name, _)| (*name).cmp(stem))
        .ok()
        .map(|index| PICTURES[index].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_emoji_teams_lacks_has_its_fluent_picture() {
        let path = picture_path("\u{1f600}").expect("grinning face");
        assert_eq!(path, "fluent-emoji/1f600.png");
        assert!(picture_bytes(&path).is_some_and(|bytes| bytes.starts_with(b"\x89PNG")));
        // Upstream's metadata names this one without its arrow; the file follows the code points.
        assert!(picture_path("\u{1f469}\u{200d}\u{1f9bc}\u{200d}\u{27a1}\u{fe0f}").is_some());
        // The variation selector does not matter: U+1F3F3 U+FE0F U+200D U+1F308 is the rainbow flag.
        assert!(picture_path("\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}").is_some());
    }

    #[test]
    fn emoji_with_a_teams_picture_or_without_a_fluent_one_have_none() {
        // Thumbs up has a Teams picture; the Italian flag has no Fluent 3D picture.
        assert!(picture_path("\u{1f44d}").is_none());
        assert!(picture_path("\u{1f1ee}\u{1f1f9}").is_none());
        assert!(picture_bytes("fluent-emoji/nothing.png").is_none());
    }

    #[test]
    fn the_table_is_sorted_for_the_binary_search() {
        assert!(PICTURES.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    #[test]
    fn every_bundled_picture_is_in_the_table() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/assets/fluent-emoji");
        let mut files: Vec<String> = std::fs::read_dir(folder)
            .expect("fluent-emoji folder")
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                Some(name.strip_suffix(".png")?.to_owned())
            })
            .collect();
        files.sort();
        let table: Vec<&str> = PICTURES.iter().map(|(name, _)| *name).collect();
        assert_eq!(files, table);
    }

    #[test]
    fn no_bundled_picture_stands_in_for_a_teams_one() {
        let teams: std::collections::HashSet<String> =
            include_str!("../../../../app/assets/emoticons.tsv")
                .lines()
                .filter_map(|line| line.split('\t').nth(1))
                .map(stem)
                .collect();
        for (name, _) in PICTURES {
            assert!(!teams.contains(*name), "{name} has a Teams picture");
        }
    }
}
