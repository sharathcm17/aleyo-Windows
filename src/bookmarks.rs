//! Reads the bookmarks file that every major browser can export.
use crate::store::{Bookmark, Page};

pub fn import(html: &str) -> Vec<Bookmark> {
    let mut out = vec![];
    // One entry per open <DL>. Toolbar-style roots have no name of their own.
    let (mut path, mut heading): (Vec<Option<String>>, Option<String>) = (vec![], None);
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        let Some(end) = tag_end(rest) else { break };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let name = tag.split(|c: char| c.is_whitespace()).next().unwrap_or("").to_ascii_lowercase();
        let text = || plain(&rest[..rest.find('<').unwrap_or(rest.len())]);
        match name.as_str() {
            "h3" => heading = (attribute(tag, "personal_toolbar_folder").is_none()).then(text).filter(|t| !t.is_empty()),
            "dl" => path.push(heading.take()),
            "/dl" => drop(path.pop()),
            "a" => {
                let url = attribute(tag, "href").unwrap_or_default();
                if url.starts_with("http://") || url.starts_with("https://") {
                    let folder = path.iter().flatten().cloned().collect::<Vec<_>>().join(" / ");
                    out.push(Bookmark { page: Page { url, title: text() }, folder });
                }
            }
            _ => {}
        }
    }
    out
}

/// The closing `>`, skipping any inside quotes.
fn tag_end(s: &str) -> Option<usize> {
    let mut quoted = false;
    s.char_indices().find_map(|(i, c)| {
        quoted ^= c == '"';
        (c == '>' && !quoted).then_some(i)
    })
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.to_ascii_lowercase().find(&format!(" {name}=\""))? + name.len() + 3;
    let value = &tag[at..];
    Some(plain(&value[..value.find('"')?]))
}

fn plain(s: &str) -> String {
    let s = s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'");
    s.replace("&amp;", "&").trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_names_survive() {
        let found = import(r#"<!DOCTYPE NETSCAPE-Bookmark-file-1><H1>Bookmarks</H1><DL><p>
            <DT><H3 ADD_DATE="1" PERSONAL_TOOLBAR_FOLDER="true">Bookmarks bar</H3><DL><p>
              <DT><A HREF="https://a.com/?x=1&amp;y=2" ICON="data:image/png;base64,AA>A">Tom &amp; Co</A>
              <DT><H3>Work</H3><DL><p>
                <DT><H3>Docs</H3><DL><p><DT><A HREF="https://b.com/">B</A></DL><p>
                <DT><A HREF="https://c.com/">C</A>
              </DL><p>
              <DT><A HREF="javascript:alert(1)">no</A>
              <DT><A HREF="https://d.com/">D</A>
            </DL><p></DL>"#);
        let got: Vec<_> = found.iter().map(|b| (b.page.url.as_str(), b.page.title.as_str(), b.folder.as_str())).collect();
        assert_eq!(got, [
            ("https://a.com/?x=1&y=2", "Tom & Co", ""),
            ("https://b.com/", "B", "Work / Docs"),
            ("https://c.com/", "C", "Work"),
            ("https://d.com/", "D", ""),
        ]);
    }
}
