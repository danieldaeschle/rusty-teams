use std::sync::OnceLock;

const CATALOG: &str = include_str!("../../../app/assets/stickers.tsv");
const IMAGE_BASE: &str = chatsvc::teams_cdn::STICKER_BASE_URL;
const PREVIEW_BASE: &str = chatsvc::teams_cdn::STICKER_PREVIEW_BASE_URL;
const IMAGE_VERSION: u32 = 5;
const MEME: &str = "Meme";
const POPULAR_IDS: [&str; 6] = [
    "Clippy_HelloThere",
    "OfficeDrama_HighFive",
    "WordArt_Awesome",
    "Octocorn_Coffee",
    "Teamsquatch_Yes",
    "Bee_Angry",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Sticker {
    pub id: &'static str,
    pub category: &'static str,
    pub file: &'static str,
    pub name: &'static str,
    /// The text can be changed before the sticker is added.
    pub edit: Option<StickerEdit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StickerEdit {
    /// The picture without its text.
    template: &'static str,
    pub caption: Caption,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caption {
    Region {
        area: Area,
        color: &'static str,
        text: &'static str,
    },
    /// The two lines of a meme.
    TopAndBottom,
}

/// In pixels of the template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Area {
    fn parse(text: &str) -> Option<Area> {
        let mut edges = text.split(',').map(|edge| edge.parse().ok());
        Some(Area {
            left: edges.next()??,
            top: edges.next()??,
            right: edges.next()??,
            bottom: edges.next()??,
        })
    }
}

impl StickerEdit {
    fn parse(
        category: &str,
        mut fields: impl Iterator<Item = &'static str>,
    ) -> Option<StickerEdit> {
        let template = fields.next()?;
        let caption = match category {
            MEME => Caption::TopAndBottom,
            _ => Caption::Region {
                area: Area::parse(fields.next()?)?,
                color: fields.next()?,
                text: fields.next()?,
            },
        };
        Some(StickerEdit { template, caption })
    }
}

fn picture_url(category: &str, file: &str) -> String {
    let size = match category {
        MEME => "500x500",
        _ => "250x250",
    };
    let folder = category.to_lowercase();
    format!("{IMAGE_BASE}/{folder}-{size}/{file}?v={IMAGE_VERSION}")
}

impl Sticker {
    pub fn url(&self) -> String {
        picture_url(self.category, self.file)
    }

    /// What the picker shows: a small still picture, even for an animated sticker.
    /// Only this picture has the text of an editable sticker.
    pub fn preview_url(&self) -> String {
        let (category, file) = (self.category, self.file.replace(".gif", ".png"));
        match category {
            MEME => format!("{PREVIEW_BASE}/meme/assets/Preview/{file}?v={IMAGE_VERSION}"),
            _ => format!(
                "{PREVIEW_BASE}/stickers/en-us/assets/{category}/Preview/{file}?v={IMAGE_VERSION}"
            ),
        }
    }

    pub fn template_url(&self, edit: &StickerEdit) -> String {
        picture_url(self.category, edit.template)
    }
}

fn catalog() -> &'static [Sticker] {
    static PARSED: OnceLock<Vec<Sticker>> = OnceLock::new();
    PARSED.get_or_init(|| {
        CATALOG
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let (id, category) = (fields.next()?, fields.next()?);
                Some(Sticker {
                    id,
                    category,
                    file: fields.next()?,
                    name: fields.next()?,
                    edit: StickerEdit::parse(category, fields),
                })
            })
            .collect()
    })
}

pub fn popular() -> Vec<&'static Sticker> {
    POPULAR_IDS
        .iter()
        .filter_map(|id| catalog().iter().find(|sticker| sticker.id == *id))
        .collect()
}

pub fn categories() -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    for sticker in catalog() {
        if !found.contains(&sticker.category) {
            found.push(sticker.category);
        }
    }
    found
}

pub fn in_category(category: &str) -> Vec<&'static Sticker> {
    catalog()
        .iter()
        .filter(|sticker| sticker.category == category)
        .collect()
}

/// `OfficeDrama` becomes "Office Drama", `CatsInSuits` becomes "Cats in Suits", `BMac` stays.
pub fn category_label(category: &str) -> String {
    let mut label = String::new();
    let mut previous: Option<char> = None;
    for character in category.chars() {
        if character.is_uppercase() && previous.is_some_and(char::is_lowercase) {
            label.push(' ');
        }
        label.push(character);
        previous = Some(character);
    }
    label
        .split(' ')
        .enumerate()
        .map(|(index, word)| match word {
            "In" | "Of" | "And" if index > 0 => word.to_lowercase(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn search(query: &str) -> Vec<&'static Sticker> {
    let query = query.trim().to_lowercase();
    catalog()
        .iter()
        .filter(|sticker| {
            [sticker.name, sticker.id, sticker.category]
                .iter()
                .any(|field| field.to_lowercase().contains(&query))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_parses_every_row() {
        assert_eq!(catalog().len(), CATALOG.lines().count());
        assert!(catalog().iter().all(|sticker| !sticker.file.is_empty()));
    }

    #[test]
    fn urls_use_the_lowercase_category_folder() {
        let sticker = catalog()
            .iter()
            .find(|sticker| sticker.id == "Clippy_HelloThere")
            .unwrap();
        assert_eq!(
            sticker.url(),
            "https://statics.teams.cdn.office.net/evergreen-assets/stickerassets/clippy-250x250/Clippy_HelloThere.gif?v=5"
        );
        assert_eq!(
            sticker.preview_url(),
            "https://statics.teams.cdn.office.net/evergreen-assets/funstuff/stickers/en-us/assets/Clippy/Preview/Clippy_HelloThere.png?v=5"
        );
    }

    #[test]
    fn the_office_stickers_and_memes_can_be_edited() {
        for sticker in catalog() {
            let editable = ["OfficeDrama", "Meme", "Designers", "Devs", "Legal"];
            assert_eq!(
                sticker.edit.is_some(),
                editable.contains(&sticker.category),
                "{}",
                sticker.id
            );
            if let Some(Caption::Region { area, color, text }) =
                sticker.edit.map(|edit| edit.caption)
            {
                assert!(area.left < area.right && area.top < area.bottom);
                assert!(color.starts_with('#') && !text.is_empty(), "{}", sticker.id);
            }
        }
        let so_cool = &in_category("OfficeDrama")[0];
        assert_eq!(
            so_cool.template_url(&so_cool.edit.unwrap()),
            "https://statics.teams.cdn.office.net/evergreen-assets/stickerassets/officedrama-250x250/OfficeDrama_SoCool_New_Template.png?v=5"
        );
        assert_eq!(
            in_category("Meme")[0].preview_url(),
            "https://statics.teams.cdn.office.net/evergreen-assets/funstuff/meme/assets/Preview/SuccessKid.png?v=5"
        );
    }

    #[test]
    fn categories_keep_the_catalog_order() {
        let found = categories();
        assert_eq!(found.first(), Some(&"Clippy"));
        assert_eq!(found.len(), 19);
    }

    #[test]
    fn labels_split_camel_case() {
        assert_eq!(category_label("OfficeDrama"), "Office Drama");
        assert_eq!(category_label("CatsInSuits"), "Cats in Suits");
        assert_eq!(category_label("BMac"), "BMac");
        assert_eq!(category_label("Clippy"), "Clippy");
    }

    #[test]
    fn popular_follows_the_given_order() {
        let ids: Vec<&str> = popular().iter().map(|sticker| sticker.id).collect();
        assert_eq!(ids[0], "Clippy_HelloThere");
        assert_eq!(ids.len(), 6);
    }

    #[test]
    fn search_ignores_case_and_covers_name_id_and_category() {
        assert!(
            search("hello there")
                .iter()
                .any(|sticker| sticker.id == "Clippy_HelloThere")
        );
        assert!(
            search("OCTOCORN_COFFEE")
                .iter()
                .any(|sticker| sticker.id == "Octocorn_Coffee")
        );
        assert!(
            search("wordart")
                .iter()
                .all(|sticker| sticker.category == "WordArt"
                    || sticker.name.to_lowercase().contains("wordart")
                    || sticker.id.to_lowercase().contains("wordart"))
        );
        assert!(search("zzzzqqq").is_empty());
    }
}
