//! Notes as the model gets them: what is said in a recording stands where the
//! recording is, and a long note comes in parts, so nothing is out of reach.

use sqlx::{Row, SqlitePool};

/// Longest text handed to the model at once.
const PART: usize = 16_000;
/// Beyond this many notes the model gets the folders, and searches.
const LISTED: usize = 300;

pub struct Recording {
    pub media_path: Option<String>,
    pub title: Option<String>,
    pub transcript: Option<String>,
    /// "whisper", or Apple's: "apple", "kept"
    pub source: Option<String>,
}

pub async fn recordings(pool: &SqlitePool, note: i64) -> anyhow::Result<Vec<Recording>> {
    let rows = sqlx::query(
        "SELECT media_path, title, transcript, transcript_source FROM attachments
          WHERE note_id = ? AND kind = 'audio' ORDER BY id",
    )
    .bind(note)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Recording {
            media_path: r.get("media_path"),
            title: r.get("title"),
            transcript: r.get("transcript"),
            source: r.get("transcript_source"),
        })
        .collect())
}

/// `![New Recording](/media/x.m4a)` says nothing to a model: put the words there.
pub fn with_transcripts(mut text: String, recordings: &[Recording]) -> String {
    for r in recordings {
        let title = r.title.as_deref().unwrap_or("Recording");
        let said = match r.transcript.as_deref().filter(|t| !t.trim().is_empty()) {
            None => format!("[Recording “{title}”: not transcribed yet]"),
            Some(t) => {
                let by = match r.source.as_deref() {
                    None | Some("whisper") => "",
                    Some(_) => " by Apple, which mishears words",
                };
                format!("[Recording “{title}”, transcript{by}: {}]", t.trim())
            }
        };
        let place = r.media_path.as_deref().and_then(|path| {
            let link = format!("]({path})");
            let end = text.find(&link)?;
            Some((text[..end].rfind("![")?, end + link.len()))
        });
        match place {
            Some((from, to)) => text.replace_range(from..to, &said),
            None => {
                text.push_str("\n\n");
                text.push_str(&said);
            }
        }
    }
    text
}

/// Pieces of at most `PART` bytes, cut at the end of a line where possible.
pub fn parts(text: &str) -> Vec<&str> {
    let mut left = text;
    let mut out = vec![];
    while left.len() > PART {
        let most = left.floor_char_boundary(PART);
        let cut = match left[..most].rfind('\n') {
            // a cut far from the end would only make more parts
            Some(i) if i > PART / 2 => i + 1,
            _ => most,
        };
        out.push(&left[..cut]);
        left = &left[cut..];
    }
    out.push(left);
    out
}

/// The part that says most about these words: first the one with the most
/// different words, then the one that repeats them most.
pub fn part_about(parts: &[&str], about: &str) -> Option<usize> {
    let words: Vec<String> = about
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 2)
        .map(str::to_lowercase)
        .collect();
    let score = |part: &str| {
        let part = part.to_lowercase();
        let hits: Vec<usize> = words
            .iter()
            .map(|w| part.matches(w.as_str()).count())
            .collect();
        (hits.iter().filter(|n| **n > 0).count(), hits.iter().sum())
    };
    (0..parts.len())
        .map(|i| (score(parts[i]), i))
        .filter(|((different, _), _)| *different > 0)
        // the earliest of equals
        .max_by_key(|(score, i): &((usize, usize), usize)| (*score, std::cmp::Reverse(*i)))
        .map(|(_, i)| i)
}

/// The headings of a long note and the part each is in, so that a model can go
/// straight to one. Only the higher ones where there are very many.
pub fn outline(parts: &[&str]) -> String {
    const MOST: usize = 4_000;
    let mut headings: Vec<(usize, usize, &str)> = vec![]; // part, level, text
    let mut code = false;
    for (i, part) in parts.iter().enumerate() {
        for line in part.lines() {
            if line.trim_start().starts_with("```") {
                code = !code;
            }
            let level = line.bytes().take_while(|b| *b == b'#').count();
            if !code
                && (1..=6).contains(&level)
                && let Some(text) = line[level..].strip_prefix(' ')
            {
                headings.push((i + 1, level, text.trim()));
            }
        }
    }
    let list = |deepest: usize| {
        let mut out = String::new();
        let mut last = 0;
        for (part, _, text) in headings.iter().filter(|h| h.1 <= deepest) {
            if *part != last {
                out.push_str(&format!("\npart {part}: {text}"));
                last = *part;
            } else {
                out.push_str("; ");
                out.push_str(text);
            }
        }
        out
    };
    (1..=6)
        .rev()
        .map(list)
        .find(|o| o.len() <= MOST)
        .unwrap_or_default()
}

/// A note's name as a model may write it: "[[Seneca]]", "Interests/Books/Seneca",
/// or "Seneca (2 recordings)" as in the index.
pub fn plain_name(name: &str) -> &str {
    let name = name.trim().trim_start_matches("[[").trim_end_matches("]]");
    let name = name.rsplit_once('/').map_or(name, |(_, last)| last);
    match name.rsplit_once(" (") {
        Some((title, held))
            if held.ends_with("recordings)")
                || held.ends_with("recording)")
                || held.ends_with("pictures)")
                || held.ends_with("picture)") =>
        {
            title
        }
        _ => name,
    }
}

/// Every note by name, so the model knows what there is without having to guess
/// a search, and which ones hold recordings or pictures.
pub async fn index(pool: &SqlitePool) -> anyhow::Result<String> {
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT n.folder_path, n.title, count(CASE WHEN a.kind = 'audio' THEN 1 END),
                count(CASE WHEN a.kind = 'image' THEN 1 END)
           FROM notes n LEFT JOIN attachments a ON a.note_id = n.id
          GROUP BY n.id ORDER BY n.folder_path, n.title",
    )
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok("none yet".into());
    }
    let named = rows.len() <= LISTED;
    let mut out = String::new();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let folder = if group[0].0.is_empty() {
            "no folder"
        } else {
            &group[0].0
        };
        let what = if named {
            let titles: Vec<String> = group
                .iter()
                .map(|(_, title, audio, images)| format!("{title}{}", holds(*audio, *images)))
                .collect();
            titles.join("; ")
        } else {
            format!("{} notes", group.len())
        };
        out.push_str(&format!("\n- {folder}: {what}"));
    }
    Ok(out)
}

/// " (2 recordings, 1 picture)", or nothing.
fn holds(audio: i64, images: i64) -> String {
    let some = |n: i64, what: &str| {
        (n > 0).then(|| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
    };
    let all: Vec<String> = [some(audio, "recording"), some(images, "picture")]
        .into_iter()
        .flatten()
        .collect();
    if all.is_empty() {
        String::new()
    } else {
        format!(" ({})", all.join(", "))
    }
}

/// What the browser says is open, "Seneca (/wiki/seneca)", with what a model
/// needs to know about it: this is what "here" and "these recordings" mean.
pub async fn describe_page(pool: &SqlitePool, page: String) -> anyhow::Result<String> {
    let Some(slug) = page
        .rsplit_once("(/wiki/")
        .and_then(|(_, rest)| rest.split([')', '?', '#']).next())
    else {
        return Ok(page);
    };
    let found: Option<(String, i64, i64)> = sqlx::query_as(
        "SELECT n.title, count(CASE WHEN a.kind = 'audio' THEN 1 END),
                count(CASE WHEN a.kind = 'image' THEN 1 END)
           FROM notes n LEFT JOIN attachments a ON a.note_id = n.id
          WHERE n.slug = ? GROUP BY n.id",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await?;
    Ok(match found {
        Some((title, audio, images)) => format!(
            "the note “{title}”{}. If the question may be about it, read it with read_note first.",
            holds(audio, images)
        ),
        None => page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording(path: &str, transcript: Option<&str>, source: &str) -> Recording {
        Recording {
            media_path: Some(path.into()),
            title: Some("New Recording".into()),
            transcript: transcript.map(Into::into),
            source: Some(source.into()),
        }
    }

    #[test]
    fn transcripts_stand_where_the_recording_is() {
        let note = "Before\n\n![New Recording](/media/a.m4a)\n\nBetween ![pic](/media/p.png)\n\n![x](/media/b.m4a)";
        let text = with_transcripts(
            note.into(),
            &[
                recording("/media/a.m4a", Some(" Learn how to live. "), "whisper"),
                recording("/media/b.m4a", Some("Chapter 7"), "apple"),
                recording("/media/gone.m4a", None, "apple"),
            ],
        );
        assert_eq!(
            text,
            "Before\n\n[Recording “New Recording”, transcript: Learn how to live.]\n\nBetween ![pic](/media/p.png)\n\n\
             [Recording “New Recording”, transcript by Apple, which mishears words: Chapter 7]\n\n\
             [Recording “New Recording”: not transcribed yet]"
        );
    }

    #[test]
    fn parts_lose_nothing_and_respect_characters() {
        assert_eq!(parts(""), [""]);
        assert_eq!(parts("short"), ["short"]);
        let lines = "un rând cu diacritice: ăâîșț\n".repeat(2000);
        let one_line = "ăâîșț".repeat(9000);
        for text in [&lines, &one_line] {
            let p = parts(text);
            assert!(p.len() > 1 && p.iter().all(|x| x.len() <= PART && !x.is_empty()));
            assert_eq!(&p.concat(), text);
        }
        assert!(parts(&lines).iter().all(|p| p.ends_with('\n')));
    }

    #[test]
    fn an_outline_leaves_out_code_and_details() {
        let p = [
            "# Rust\ntext\n## Stack\n```toml\n# not a heading\n",
            "# nor this\n```\n#tag\n## Heap\n",
        ];
        assert_eq!(outline(&p), "\npart 1: Rust; Stack\npart 2: Heap");
        let many = format!("# Top\n{}", "### A detail of something\n".repeat(500));
        assert_eq!(outline(&[&many]), "\npart 1: Top");
        assert_eq!(outline(&["no headings"]), "");
    }

    #[test]
    fn names_as_models_write_them() {
        for name in [
            "Seneca",
            "[[Seneca]]",
            "Interests/Books/Seneca",
            "Seneca (2 recordings)",
            "Seneca (1 recording, 1 picture)",
        ] {
            assert_eq!(plain_name(name), "Seneca");
        }
        assert_eq!(
            plain_name("Architecture (HudAgents)"),
            "Architecture (HudAgents)"
        );
    }

    #[test]
    fn the_part_about_something() {
        let p = [
            "Ownership and moves",
            "Pin, Pin, Pin",
            "how Pin works with Future",
            "Pin and Future",
        ];
        assert_eq!(part_about(&p, "pin future"), Some(2)); // both words; the earlier one
        assert_eq!(part_about(&p, "PIN"), Some(1));
        assert_eq!(part_about(&p, "tokio"), None);
        assert_eq!(part_about(&p, ""), None);
    }
}
