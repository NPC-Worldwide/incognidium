use crate::persistence::{load_user_data, save_user_data, Bookmark};

/// URL prefix used to mark a Bookmark entry as a folder placeholder.
pub const FOLDER_URL_PREFIX: &str = "about:bookmarks?folder=";

pub fn folder_url(name: &str) -> String {
    format!("{}{}", FOLDER_URL_PREFIX, urlencoding::encode(name))
}

pub fn is_bookmark_folder(url: &str) -> bool {
    url.starts_with(FOLDER_URL_PREFIX)
}

pub fn bookmark_folder_name(url: &str) -> Option<String> {
    let encoded = url.strip_prefix(FOLDER_URL_PREFIX)?;
    urlencoding::decode(encoded).ok().map(|s| s.into_owned())
}

pub fn new_folder_bookmark(name: &str) -> Bookmark {
    Bookmark {
        url: folder_url(name),
        title: name.to_string(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        folder: None,
    }
}

pub fn is_empty_folder(bookmarks: &[Bookmark], url: &str) -> bool {
    if !is_bookmark_folder(url) {
        return false;
    }
    let Some(name) = bookmark_folder_name(url) else {
        return true;
    };
    !bookmarks
        .iter()
        .any(|b| !is_bookmark_folder(&b.url) && b.folder.as_deref() == Some(name.as_str()))
}

pub fn load_bookmarks() -> Vec<Bookmark> {
    load_user_data().map(|d| d.bookmarks).unwrap_or_default()
}

pub fn save_bookmarks(bookmarks: &[Bookmark]) -> std::io::Result<()> {
    let mut data = load_user_data().unwrap_or_default();
    data.bookmarks = bookmarks.to_vec();
    save_user_data(&data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_marker_helpers() {
        let url = folder_url("Work");
        assert!(is_bookmark_folder(&url));
        assert_eq!(bookmark_folder_name(&url), Some("Work".to_string()));
    }

    #[test]
    fn new_folder_bookmark_is_marker() {
        let bm = new_folder_bookmark("Projects");
        assert!(is_bookmark_folder(&bm.url));
        assert_eq!(bm.title, "Projects");
    }

    #[test]
    fn empty_folder_detection() {
        let folder = new_folder_bookmark("Work");
        let bookmark = Bookmark {
            url: "about:blank".to_string(),
            title: "Example bookmark".to_string(),
            created_at: 0,
            folder: Some("Work".to_string()),
        };
        assert!(is_empty_folder(&[folder.clone()], &folder.url));
        assert!(!is_empty_folder(
            &[bookmark.clone(), folder.clone()],
            &folder.url
        ));
        // A regular URL (non-folder) should not be considered an empty folder.
        assert!(!is_empty_folder(&[bookmark.clone()], &bookmark.url));
    }
}
