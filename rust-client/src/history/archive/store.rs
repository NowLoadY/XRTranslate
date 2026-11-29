//! SQLite operations, stable record identities and local-calendar deletion ranges.
use super::PAGE_SIZE;
use crate::session_coordinator::TranslationSegment;
use rusqlite::{Connection, params};
use std::{collections::HashSet, path::Path, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RecordId {
    session: String,
    stream: u64,
    turn: String,
    segment: u32,
}
impl RecordId {
    pub(super) fn belongs_to(&self, session: &str) -> bool {
        self.session == session
    }
    pub(super) fn for_segment(session: &str, segment: &TranslationSegment) -> Self {
        Self {
            session: session.into(),
            stream: segment.stream_id,
            turn: segment.turn_id.clone(),
            segment: segment.segment_index,
        }
    }
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session: row.get(0)?,
            stream: row.get(1)?,
            turn: row.get(2)?,
            segment: row.get(3)?,
        })
    }
}
#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub id: RecordId,
    pub source: String,
    pub translated: String,
    pub timestamp: String,
}
pub(crate) enum DeleteSelection {
    Record(RecordId),
    Dates { from: String, through: String },
}

pub(super) fn open_database(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_millis(500))?;
    connection.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS translations (
        session TEXT NOT NULL, stream INTEGER NOT NULL, turn TEXT NOT NULL, segment INTEGER NOT NULL,
        source TEXT NOT NULL, translated TEXT NOT NULL, search TEXT NOT NULL, saved_at INTEGER NOT NULL,
        PRIMARY KEY(session, stream, turn, segment));
        CREATE INDEX IF NOT EXISTS translations_recent ON translations(saved_at DESC);
        CREATE TABLE IF NOT EXISTS vocabulary_folders (
            id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL COLLATE NOCASE UNIQUE);
        CREATE TABLE IF NOT EXISTS vocabulary_revision (
            id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL);
        INSERT OR IGNORE INTO vocabulary_revision VALUES(1,0);
        INSERT OR IGNORE INTO vocabulary_folders(id,name) VALUES (1,'');
        CREATE TABLE IF NOT EXISTS vocabulary (
            id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER NOT NULL REFERENCES vocabulary_folders(id),
            source TEXT NOT NULL, translated TEXT NOT NULL, source_lang TEXT NOT NULL,
            target_lang TEXT NOT NULL, search TEXT NOT NULL, saved_at INTEGER NOT NULL,
            UNIQUE(folder_id,source,translated,source_lang,target_lang));
        CREATE INDEX IF NOT EXISTS vocabulary_recent ON vocabulary(folder_id,saved_at DESC);
        CREATE TABLE IF NOT EXISTS vocabulary_examples (
            source TEXT NOT NULL, source_lang TEXT NOT NULL, target_lang TEXT NOT NULL,
            translated TEXT NOT NULL, sentence TEXT NOT NULL DEFAULT '', back_translation TEXT NOT NULL DEFAULT '',
            sentence_lang TEXT NOT NULL DEFAULT '',
            PRIMARY KEY(source,source_lang,target_lang,translated));
        PRAGMA foreign_keys=ON;")?;
    let has_sentence_language: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('vocabulary_examples') WHERE name='sentence_lang')",
        [],
        |row| row.get(0),
    )?;
    if !has_sentence_language {
        connection.execute_batch(
            "ALTER TABLE vocabulary_examples ADD COLUMN sentence_lang TEXT NOT NULL DEFAULT '';",
        )?;
    }
    Ok(connection)
}
pub(super) fn save(
    database: &mut Connection,
    session: &str,
    segments: &[TranslationSegment],
    replace: bool,
) -> rusqlite::Result<()> {
    let transaction = database.transaction()?;
    if replace && let Some(first) = segments.first() {
        transaction.execute(
            "DELETE FROM translations WHERE session=?1 AND stream=?2 AND turn=?3",
            params![session, first.stream_id, first.turn_id],
        )?;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    for segment in segments {
        let mut translated = segment.translated.clone().unwrap_or_default();
        for extra in &segment.additional_translations {
            translated.push('\n');
            translated.push_str(&extra.translated_text);
        }
        let searchable = format!("{}\n{}", segment.source, translated).to_lowercase();
        transaction.execute("INSERT INTO translations VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
            ON CONFLICT(session,stream,turn,segment) DO UPDATE SET source=excluded.source,translated=excluded.translated,search=excluded.search",
            params![session, segment.stream_id, segment.turn_id, segment.segment_index, segment.source, translated, searchable, now])?;
    }
    transaction.commit()
}
pub(super) fn search(
    database: &Connection,
    query: &str,
    offset: usize,
) -> rusqlite::Result<Vec<Record>> {
    let mut statement = database.prepare_cached("SELECT session,stream,turn,segment,source,translated,strftime('%Y-%m-%d %H:%M',saved_at/1000,'unixepoch','localtime') FROM translations WHERE instr(search,?1)>0 ORDER BY saved_at DESC,rowid DESC LIMIT ?2 OFFSET ?3")?;
    statement
        .query_map(
            params![query.trim().to_lowercase(), PAGE_SIZE + 1, offset],
            |row| {
                Ok(Record {
                    id: RecordId::read(row)?,
                    source: row.get(4)?,
                    translated: row.get(5)?,
                    timestamp: row.get(6)?,
                })
            },
        )?
        .collect()
}

/// Snapshot identities before confirmation so later arrivals are never swept in.
pub(super) fn prepare_deletion(
    recent: &Connection,
    saved: Option<&Connection>,
    selection: &DeleteSelection,
) -> Result<Vec<RecordId>, String> {
    let mut ids = HashSet::new();
    let bounds = match selection {
        DeleteSelection::Dates { from, through } => Some(date_bounds(recent, from, through)?),
        DeleteSelection::Record(_) => None,
    };
    for db in std::iter::once(recent).chain(saved) {
        match selection {
            DeleteSelection::Record(id) => {
                let found: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM translations WHERE session=?1 AND stream=?2 AND turn=?3 AND segment=?4)",
                    params![id.session, id.stream, id.turn, id.segment], |row| row.get(0),
                ).map_err(|e| e.to_string())?;
                if found {
                    ids.insert(id.clone());
                }
            }
            DeleteSelection::Dates { .. } => {
                let (start, end) = bounds.unwrap();
                let mut statement = db.prepare_cached(
                    "SELECT session,stream,turn,segment FROM translations WHERE saved_at>=?1 AND saved_at<?2",
                ).map_err(|e| e.to_string())?;
                let rows = statement
                    .query_map(params![start, end], RecordId::read)
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    ids.insert(row.map_err(|e| e.to_string())?);
                }
            }
        }
    }
    Ok(ids.into_iter().collect())
}

fn date_bounds(db: &Connection, from: &str, through: &str) -> Result<(i64, i64), String> {
    let date_shape = |s: &str| {
        s.len() == 10
            && s.bytes().enumerate().all(|(i, c)| {
                if i == 4 || i == 7 {
                    c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            })
    };
    let invalid =
        || "Enter valid dates as YYYY-MM-DD, with the start no later than the end.".to_owned();
    if !date_shape(from) || !date_shape(through) || from > through {
        return Err(invalid());
    }
    let (valid, start, end): (bool, Option<i64>, Option<i64>) = db
        .query_row(
            "SELECT coalesce(date(?1,'+0 days')=?1 AND date(?2,'+0 days')=?2,0),
            unixepoch(?1,'utc')*1000, unixepoch(?2,'+1 day','utc')*1000",
            params![from, through],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|e| e.to_string())?;
    match (valid, start, end) {
        (true, Some(start), Some(end)) if start < end => Ok((start, end)),
        _ => Err(invalid()),
    }
}

pub(super) fn remove(database: &mut Connection, ids: &[RecordId]) -> rusqlite::Result<()> {
    let transaction = database.transaction()?;
    {
        let mut statement = transaction.prepare_cached(
            "DELETE FROM translations WHERE session=?1 AND stream=?2 AND turn=?3 AND segment=?4",
        )?;
        for id in ids {
            statement.execute(params![id.session, id.stream, id.turn, id.segment])?;
        }
    }
    transaction.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::archive::vocabulary::{self, Action, Entry, Example, Output};

    #[test]
    fn wordbook_import_is_atomic_and_preserves_saved_translations() {
        let mut db = open_database(Path::new(":memory:")).unwrap();
        let import = |text: &str| Action::Import {
            folder: 1,
            source_lang: "English".into(),
            target_lang: "zh".into(),
            text: text.into(),
        };
        let count = |db: &Connection| {
            db.query_row("SELECT count(*) FROM vocabulary", [], |row| {
                row.get::<_, usize>(0)
            })
            .unwrap()
        };
        let saved = vocabulary::execute(
            &mut db,
            &import("\u{feff}Quorvex\r\n\nQuorvex\nportal\t传送门"),
        )
        .unwrap();
        assert!(matches!(
            saved,
            Output::Imported {
                added: 2,
                skipped: 1
            }
        ));
        assert!(vocabulary::execute(&mut db, &import("first\n\tmissing word")).is_err());
        assert_eq!(count(&db), 2);
        let get = Action::Detail {
            folder: 1,
            source: "Quorvex".into(),
            source_lang: "en".into(),
        };
        let Output::Detail(rows) = vocabulary::execute(&mut db, &get).unwrap() else {
            panic!()
        };
        let mut pending = rows[0].clone();
        assert!(pending.entry.translated.is_empty());
        let saved = vocabulary::execute(&mut db, &import("portal\nQuorvex\t先驱")).unwrap();
        assert!(matches!(
            saved,
            Output::Imported {
                added: 1,
                skipped: 1
            }
        ));
        pending.entry.translated = "late reply".into();
        vocabulary::execute(
            &mut db,
            &Action::FillTranslation {
                id: pending.id,
                entry: pending.entry,
            },
        )
        .unwrap();
        let Output::Detail(rows) = vocabulary::execute(&mut db, &get).unwrap() else {
            panic!()
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].entry.translated, "先驱");
        assert_eq!(count(&db), 2);
        let revision_before: i64 = db
            .query_row("SELECT revision FROM vocabulary_revision WHERE id=1", [], |r| {
                r.get(0)
            })
            .unwrap();
        let Output::Exported(exported) =
            vocabulary::execute(&mut db, &Action::Export { folder: 1 }).unwrap()
        else {
            panic!()
        };
        assert_eq!(exported.len(), 2);
        assert!(
            exported
                .iter()
                .any(|item| item.source == "Quorvex" && item.translated == "先驱")
        );
        let revision_after: i64 = db
            .query_row("SELECT revision FROM vocabulary_revision WHERE id=1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(revision_before, revision_after);

        vocabulary::execute(
            &mut db,
            &Action::RemoveWords {
                folder: 1,
                words: vec![
                    ("Quorvex".into(), "en".into()),
                    ("portal".into(), "en".into()),
                ],
            },
        )
        .unwrap();
        assert_eq!(count(&db), 0);
    }

    #[test]
    fn vocabulary_example_migration_preserves_old_content_and_new_direction() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("history.sqlite");
        let legacy = Connection::open(&path).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE vocabulary_examples (
                    source TEXT NOT NULL, source_lang TEXT NOT NULL, target_lang TEXT NOT NULL,
                    translated TEXT NOT NULL, sentence TEXT NOT NULL DEFAULT '', back_translation TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY(source,source_lang,target_lang,translated));
                INSERT INTO vocabulary_examples VALUES ('resilient','en','zh','有韧性的','这是一棵有韧性的树。','This tree is resilient.');",
            )
            .unwrap();
        drop(legacy);

        let mut database = open_database(&path).unwrap();
        let entry = Entry {
            source: "resilient".into(),
            translated: "有韧性的".into(),
            source_lang: "en".into(),
            target_lang: "zh".into(),
        };
        vocabulary::execute(
            &mut database,
            &Action::Add {
                folder: vocabulary::DEFAULT_FOLDER,
                entry: entry.clone(),
            },
        )
        .unwrap();
        let detail = Action::Detail {
            folder: vocabulary::DEFAULT_FOLDER,
            source: entry.source.clone(),
            source_lang: entry.source_lang.clone(),
        };
        let Output::Detail(rows) = vocabulary::execute(&mut database, &detail).unwrap() else {
            panic!("expected the saved word");
        };
        assert_eq!(rows[0].example.sentence, "这是一棵有韧性的树。");
        assert_eq!(rows[0].example.back_translation, "This tree is resilient.");
        assert!(rows[0].example.sentence_lang.is_empty());

        vocabulary::execute(
            &mut database,
            &Action::SaveExample {
                entry,
                example: Example {
                    sentence: "A resilient tree survives the storm.".into(),
                    back_translation: String::new(),
                    sentence_lang: "en".into(),
                },
            },
        )
        .unwrap();
        drop(database);

        let mut reopened = open_database(&path).unwrap();
        let Output::Detail(rows) = vocabulary::execute(&mut reopened, &detail).unwrap() else {
            panic!("expected the saved word after reopening");
        };
        assert_eq!(
            rows[0].example.sentence,
            "A resilient tree survives the storm."
        );
        assert_eq!(rows[0].example.sentence_lang, "en");
        assert!(rows[0].example.back_translation.is_empty());
    }
}
