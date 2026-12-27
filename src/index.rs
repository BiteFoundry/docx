//! Private, incremental document index shared by the editor and search transports.
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf, MAIN_SEPARATOR},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, ensure, Context, Result};
use bitefoundry_docx::{BodyBlock, OpcConfig};
use bitefoundry_sqlite::{
    build_contextual_snippet, build_fts5_query, ensure_fts5_table, escape_like,
    is_corruption_error, quarantine_corrupt_db, run_migrations, should_use_like_fallback,
    FtsTokenizer, SqlitePool,
};
use rusqlite::{
    params, params_from_iter, Connection, OpenFlags, OptionalExtension, Transaction,
    TransactionBehavior,
};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use crate::ops::{self, PathScope};

const FIELDS: [&str; 5] = ["file_name", "dir_path", "title", "headings", "body_text"];
// Descending BM25 column weight, also used to choose the snippet for multi-field matches.
const MATCH_PRIORITY: [(usize, MatchKind); 5] = [
    (0, MatchKind::Name),
    (2, MatchKind::Title),
    (3, MatchKind::Heading),
    (1, MatchKind::Dir),
    (4, MatchKind::Body),
];
const RECENT: &str = "last_opened_ms DESC, open_count DESC, mtime_ms DESC, path ASC";
const DIRECTORY: &str = "(?1 IS NULL OR d.dir_path = ?1 OR (instr(d.dir_path, ?1)=1 AND d.dir_path LIKE ?2 ESCAPE '\\'))";
const OPENED: &str = "UPDATE docs SET open_count=open_count+1,last_opened_ms=?2 WHERE path=?1";

#[derive(Clone)]
pub struct DocIndex {
    pool: SqlitePool,
    tokenizer: FtsTokenizer,
}

#[derive(Debug, Default, Serialize)]
pub struct ScanStats {
    pub indexed: usize,
    pub unchanged: usize,
    pub removed: usize,
}

#[derive(Debug, Serialize)]
pub struct IndexStatus {
    pub doc_count: i64,
    pub root_count: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Name,
    Dir,
    Title,
    Heading,
    Body,
    Fuzzy,
    Recent,
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchHit {
    #[serde(serialize_with = "serialize_path")]
    pub path: PathBuf,
    pub file_name: String,
    pub title: String,
    pub snippet: String,
    pub match_kind: MatchKind,
}

pub fn default_db_path() -> PathBuf {
    std::env::var_os("DOCX_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("docx-cli")
        })
        .join("index.db")
}

fn migration(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE index_roots(root_path TEXT PRIMARY KEY, last_scan_ms INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE docs(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, dir_path TEXT NOT NULL,
        file_name TEXT NOT NULL, title TEXT NOT NULL DEFAULT '', mtime_ms INTEGER NOT NULL DEFAULT 0,
        size_bytes INTEGER NOT NULL DEFAULT 0, body_indexed INTEGER NOT NULL DEFAULT 0,
        open_count INTEGER NOT NULL DEFAULT 0, last_opened_ms INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX idx_docs_dir ON docs(dir_path);
        CREATE INDEX idx_docs_recent ON docs(last_opened_ms DESC,open_count DESC);")?;
    ensure_fts5_table(tx, "docs_fts", &FIELDS, None, None)?;
    Ok(())
}

fn tokenizer(pool: &SqlitePool) -> Result<FtsTokenizer> {
    let trigram: bool = pool.write_conn().query_row(
        "SELECT instr(lower(sql),'trigram')>0 FROM sqlite_master WHERE type='table' AND name='docs_fts'",
        [], |r| r.get(0))?;
    Ok(if trigram {
        FtsTokenizer::Trigram
    } else {
        FtsTokenizer::Unicode61
    })
}

/// A closed index as an immutable database: SQLite then creates no `-wal` or `-shm` beside it.
fn open_closed(path: &Path) -> Result<SqlitePool> {
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_encoded_bytes() {
        uri.push_str(&format!("%{byte:02X}"));
    }
    uri.push_str("?immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    // An in-memory pool serves every read from its one connection, which this one replaces.
    let pool = SqlitePool::open_in_memory()?;
    *pool.write_conn() = Connection::open_with_flags(uri, flags)?;
    Ok(pool)
}

impl DocIndex {
    fn writable(pool: SqlitePool) -> Result<Self> {
        run_migrations(&mut pool.write_conn(), &[(1, migration)])?;
        Ok(Self {
            tokenizer: tokenizer(&pool)?,
            pool,
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        let open = || Self::writable(SqlitePool::open(path)?);
        match open() {
            Err(e) if is_corruption_error(&e) => {
                quarantine_corrupt_db(path)?;
                open()
            }
            result => result,
        }
    }

    pub fn open_default() -> Result<Self> {
        Self::open(&default_db_path())
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::writable(SqlitePool::open_in_memory()?)
    }

    /// Opens an existing index without changing it or, when no process has it open, the files
    /// beside it. A `-wal` may hold committed rows, so such an index is read through its WAL.
    pub fn open_readonly(path: &Path) -> Result<Option<Self>> {
        if !path.try_exists()? {
            return Ok(None);
        }
        let live = ["-wal", "-journal"].iter().any(|suffix| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            Path::new(&name).exists()
        });
        let pool = match live {
            true => SqlitePool::open_readonly(path)?,
            false => open_closed(path)?,
        };
        Ok(Some(Self {
            tokenizer: tokenizer(&pool)?,
            pool,
        }))
    }

    pub fn status(&self) -> Result<IndexStatus> {
        Ok(self.pool.read_conn()?.query_row(
            "SELECT (SELECT count(*) FROM docs),(SELECT count(*) FROM index_roots)",
            [],
            |r| {
                Ok(IndexStatus {
                    doc_count: r.get(0)?,
                    root_count: r.get(1)?,
                })
            },
        )?)
    }
}

fn millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    mtime: i64,
    size: i64,
}

impl Stamp {
    fn read(path: &Path) -> io::Result<Self> {
        let m = fs::metadata(path)?;
        Ok(Self {
            mtime: millis(m.modified()?),
            size: m.len() as i64,
        })
    }

    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            mtime: row.get("mtime_ms")?,
            size: row.get("size_bytes")?,
        })
    }
}

// Canonical Unicode paths are already reversible TEXT keys. For other names, a literal
// "." component (impossible in a canonical path) marks one serialized native component.
fn native(path: &Path) -> Result<Cow<'_, str>> {
    if let Some(s) = path.to_str() {
        return Ok(Cow::Borrowed(s));
    }
    let parent = path.parent().context("invalid native path prefix")?;
    let mut key = native(parent)?.into_owned();
    if !key.ends_with(MAIN_SEPARATOR) {
        key.push(MAIN_SEPARATOR);
    }
    let name = path.file_name().context("missing native filename")?;
    match name.to_str() {
        Some(name) => key.push_str(name),
        None => {
            key.push('.');
            key.push(MAIN_SEPARATOR);
            key.push_str(&serde_json::to_string(name)?);
        }
    }
    Ok(Cow::Owned(key))
}

fn stored_path(row: &rusqlite::Row<'_>) -> rusqlite::Result<PathBuf> {
    let key = row.get_ref(0)?.as_str()?;
    let marker = if cfg!(windows) { r"\.\" } else { "/./" };
    let Some((base, rest)) = key.split_once(marker) else {
        return Ok(PathBuf::from(key));
    };
    let mut path = PathBuf::from(format!("{base}{MAIN_SEPARATOR}"));
    let mut encoded = true;
    for component in rest.split(MAIN_SEPARATOR) {
        if encoded {
            let name: OsString = serde_json::from_str(component).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(err),
                )
            })?;
            path.push(name);
            encoded = false;
        } else if component == "." {
            encoded = true;
        } else {
            path.push(component);
        }
    }
    Ok(path)
}

fn serialize_path<S: serde::Serializer>(p: &Path, ser: S) -> Result<S::Ok, S::Error> {
    match p.to_str() {
        Some(s) => ser.serialize_str(&bitefoundry_runtime::util::strip_verbatim_prefix(s)),
        None => p.as_os_str().serialize(ser),
    }
}

fn directory_args(dir: Option<&Path>) -> Result<[Option<String>; 2]> {
    let exact = dir.map(native).transpose()?.map(Cow::into_owned);
    let descendants = exact.as_ref().map(|s| {
        let prefix = s.trim_end_matches(MAIN_SEPARATOR);
        format!("{}%", escape_like(&format!("{prefix}{MAIN_SEPARATOR}")))
    });
    Ok([exact, descendants])
}

struct PendingFile {
    path: PathBuf,
    old: Option<(Stamp, bool)>,
    stamp: Stamp,
    content: Content,
}

#[derive(Default)]
struct Content {
    title: String,
    headings: String,
    body: String,
    indexed: bool,
}

impl Content {
    fn collect(&mut self, blocks: &[BodyBlock], remaining: &mut usize) {
        for block in blocks {
            if *remaining == 0 {
                break;
            }
            match block {
                BodyBlock::Paragraph(p) => {
                    let start = self.body.len();
                    for ch in p.text.chars().chain(['\n']).take(*remaining) {
                        self.body.push(ch);
                        *remaining -= 1;
                    }
                    if p.heading_level.is_some() {
                        self.headings.push_str(&self.body[start..]);
                    }
                }
                BodyBlock::Table(t) => {
                    for cell in t.rows.iter().flat_map(|row| &row.cells) {
                        if *remaining == 0 {
                            break;
                        }
                        self.collect(&cell.blocks, remaining);
                    }
                }
            }
        }
    }

    fn extract(path: &Path, stamp: Stamp) -> Self {
        let mut content = Self::default();
        if stamp.size > 32 * 1024 * 1024 {
            content.indexed = true;
        } else if let Ok(doc) = ops::open_with_config(
            path,
            OpcConfig {
                max_unpacked_bytes: 64 * 1024 * 1024,
                ..OpcConfig::default()
            },
        ) {
            content.title = doc.core_properties().title.unwrap_or_default();
            let mut remaining = 128_000;
            content.collect(doc.blocks(), &mut remaining);
            content.headings = content.headings.nfc().collect();
            content.body = content.body.nfc().collect();
            content.indexed = true;
        }
        content
    }

    fn store(&self, tx: &Transaction<'_>, path: &Path, stamp: Stamp) -> Result<()> {
        let parent = path.parent().context("document has no directory")?;
        let dir = native(parent)?;
        let name = path
            .file_name()
            .context("invalid document name")?
            .to_string_lossy();
        let id: i64 = tx.query_row("INSERT INTO docs(path,dir_path,file_name,title,mtime_ms,size_bytes,body_indexed)
            VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(path) DO UPDATE SET title=excluded.title,
            mtime_ms=excluded.mtime_ms,size_bytes=excluded.size_bytes,body_indexed=excluded.body_indexed RETURNING id",
            params![native(path)?, dir, name, self.title, stamp.mtime, stamp.size, self.indexed], |r| r.get(0))?;
        tx.execute("DELETE FROM docs_fts WHERE rowid=?1", [id])?;
        let nfc = |s: &str| s.nfc().collect::<String>();
        tx.execute("INSERT INTO docs_fts(rowid,file_name,dir_path,title,headings,body_text) VALUES (?1,?2,?3,?4,?5,?6)",
            params![id, nfc(&name), nfc(&parent.to_string_lossy()), nfc(&self.title), self.headings, self.body])?;
        Ok(())
    }
}

impl DocIndex {
    pub fn record_open(&self, path: &Path) -> Result<()> {
        self.update(path, true)
    }

    pub fn upsert_file(&self, path: &Path) -> Result<()> {
        self.update(path, false)
    }

    fn update(&self, path: &Path, opened: bool) -> Result<()> {
        let path = path.canonicalize()?;
        let key = native(&path)?;
        let stamp = Stamp::read(&path)?;
        if opened
            && self.pool.write_conn().execute(
                &format!("{OPENED} AND mtime_ms=?3 AND size_bytes=?4 AND body_indexed=1"),
                params![key, millis(SystemTime::now()), stamp.mtime, stamp.size],
            )? == 1
        {
            return Ok(());
        }
        let content = Content::extract(&path, stamp);
        let mut conn = self.pool.write_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            Stamp::read(&path)? == stamp,
            "document changed while indexing"
        );
        content.store(&tx, &path, stamp)?;
        if opened {
            tx.execute(OPENED, params![key, millis(SystemTime::now())])?;
        }
        Ok(tx.commit()?)
    }

    pub fn clear(&self, scope_dir: Option<&Path>) -> Result<usize> {
        let dir = scope_dir.map(fs::canonicalize).transpose()?;
        let args = directory_args(dir.as_deref())?;
        let mut conn = self.pool.write_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            &format!(
                "DELETE FROM docs_fts WHERE rowid IN (SELECT id FROM docs d WHERE {DIRECTORY})"
            ),
            params_from_iter(&args),
        )?;
        let removed = tx.execute(
            &format!("DELETE FROM docs AS d WHERE {DIRECTORY}"),
            params_from_iter(&args),
        )?;
        tx.execute("DELETE FROM index_roots WHERE ?1 IS NULL OR root_path=?1 OR instr(root_path,?1)=1 AND root_path LIKE ?2 ESCAPE '\\'", params_from_iter(&args))?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn scan_root(&self, root: &Path, max_depth: Option<usize>) -> Result<ScanStats> {
        let root = root.canonicalize()?;
        fs::read_dir(&root)?;
        let args = directory_args(Some(&root))?;
        let mut previous = {
            let conn = self.pool.read_conn()?;
            let mut stmt = conn.prepare(&format!(
                "SELECT path,mtime_ms,size_bytes,body_indexed FROM docs d WHERE {DIRECTORY}"
            ))?;
            let rows = stmt.query_map(args, |r| {
                Ok((stored_path(r)?, (Stamp::from_row(r)?, r.get::<_, bool>(3)?)))
            })?;
            rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        let mut stats = ScanStats::default();
        let mut batch = Vec::new();
        for entry in ignore::WalkBuilder::new(&root)
            .hidden(true)
            .git_ignore(true)
            .require_git(false)
            .max_depth(max_depth)
            .build()
            .flatten()
        {
            let p = entry.path();
            if !entry.file_type().is_some_and(|t| t.is_file())
                || !p.extension().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.eq_ignore_ascii_case("docx") || s.eq_ignore_ascii_case("docm")
                })
                || entry.file_name().to_string_lossy().starts_with("~$")
            {
                continue;
            }
            let Ok(path) = p.canonicalize() else {
                continue;
            };
            if !path.starts_with(&root) {
                continue;
            }
            let old = previous.remove(&path);
            let Ok(stamp) = Stamp::read(&path) else {
                continue;
            };
            if old == Some((stamp, true)) {
                stats.unchanged += 1;
                continue;
            }
            let content = Content::extract(&path, stamp);
            batch.push(PendingFile {
                path,
                old,
                stamp,
                content,
            });
            if batch.len() == 16 {
                stats.indexed += self.commit_scan(&mut batch)?;
            }
        }
        stats.indexed += self.commit_scan(&mut batch)?;
        let missing =
            |path: &Path| fs::metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        let removed: Vec<_> = previous
            .keys()
            .filter(|p| {
                p.strip_prefix(&root).is_ok_and(|rel| {
                    max_depth.is_none_or(|depth| rel.components().count() <= depth)
                }) && missing(p)
            })
            .collect();
        for chunk in removed.chunks(16) {
            let mut conn = self.pool.write_conn();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for path in chunk {
                if missing(path) {
                    let key = native(path)?;
                    tx.execute(
                        "DELETE FROM docs_fts WHERE rowid IN (SELECT id FROM docs WHERE path=?1)",
                        [&key],
                    )?;
                    stats.removed += tx.execute("DELETE FROM docs WHERE path=?1", [&key])?;
                }
            }
            fs::read_dir(&root)?; // Roll back the prunes if the scan root disappeared.
            tx.commit()?;
        }
        fs::read_dir(&root)?;
        self.pool.write_conn().execute(
            "INSERT INTO index_roots(root_path,last_scan_ms) VALUES (?1,?2)
             ON CONFLICT(root_path) DO UPDATE SET last_scan_ms=excluded.last_scan_ms",
            params![native(&root)?, millis(SystemTime::now())],
        )?;
        Ok(stats)
    }

    fn commit_scan(&self, batch: &mut Vec<PendingFile>) -> Result<usize> {
        if batch.is_empty() {
            return Ok(0);
        }
        let mut conn = self.pool.write_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut indexed = 0;
        for PendingFile {
            path,
            old,
            stamp,
            content,
        } in batch.drain(..)
        {
            let live = tx
                .query_row(
                    "SELECT mtime_ms,size_bytes,body_indexed FROM docs WHERE path=?1",
                    [native(&path)?],
                    |r| Ok((Stamp::from_row(r)?, r.get(2)?)),
                )
                .optional()?;
            if live == old && Stamp::read(&path).ok() == Some(stamp) {
                content.store(&tx, &path, stamp)?;
                indexed += 1;
            }
        }
        tx.commit()?;
        Ok(indexed)
    }
}

struct SearchArea {
    root: Option<PathBuf>,
    dir: Option<PathBuf>,
}

impl SearchArea {
    fn resolve(scope: &PathScope, dir: Option<&str>) -> Result<Self> {
        let root = scope.root().map(Path::to_owned);
        let dir = match dir {
            Some(raw) => {
                // The refusal names the parameter, never the directory the client guessed at.
                let resolved = scope.resolve(raw).map_err(|e| match e {
                    ops::ResolveError::Io(_, kind) => {
                        ops::ResolveError::Io("search directory".into(), kind)
                    }
                    _ => ops::ResolveError::OutsideRoot("search directory".into()),
                })?;
                let dir = resolved
                    .canonicalize()
                    .map_err(|_| anyhow!("search directory is unavailable"))?;
                ensure!(dir.is_dir(), "search directory is not a directory");
                Some(dir)
            }
            None => root.clone(),
        };
        Ok(Self { root, dir })
    }

    fn accepts(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file())
            && path.canonicalize().is_ok_and(|p| {
                self.root.as_ref().is_none_or(|root| p.starts_with(root))
                    && self.dir.as_ref().is_none_or(|dir| p.starts_with(dir))
            })
    }
}

/// Shared read-only entry point. Resolve caller inputs even if the index hasn't been created.
pub fn search_default(
    query: &str,
    scope: &PathScope,
    dir: Option<&str>,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let area = SearchArea::resolve(scope, dir)?;
    i64::try_from(limit).context("search limit is too large")?;
    let search = || match DocIndex::open_readonly(&default_db_path())? {
        Some(index) => index.search_area(query, &area, limit),
        None => Ok(Vec::new()),
    };
    search().map_err(|e| {
        if area.root.is_some() {
            anyhow!("local document index unavailable")
        } else {
            e
        }
    })
}

impl DocIndex {
    pub fn search(
        &self,
        query: &str,
        scope_dir: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let dir = scope_dir.map(fs::canonicalize).transpose()?;
        self.search_area(query, &SearchArea { root: None, dir }, limit)
    }

    pub fn search_scoped(
        &self,
        query: &str,
        scope: &PathScope,
        dir: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        self.search_area(query, &SearchArea::resolve(scope, dir)?, limit)
    }

    fn search_area(&self, query: &str, area: &SearchArea, limit: usize) -> Result<Vec<SearchHit>> {
        i64::try_from(limit).context("search limit is too large")?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let cleaned = query.replace('\0', "");
        let q: String = cleaned.trim().nfc().collect();
        let tokens: Vec<_> = q.split_whitespace().map(str::to_lowercase).collect();
        let dir = directory_args(area.dir.as_deref())?;
        let mut args = dir.to_vec();
        let mut filter = DIRECTORY.to_owned();
        let mut order = RECENT.to_owned();
        let mut extra_rank = String::new();
        let mut remaining = Vec::new();
        if !tokens.is_empty() {
            if self.tokenizer == FtsTokenizer::Trigram
                && !should_use_like_fallback(&q, self.tokenizer)
            {
                filter += " AND docs_fts MATCH ?3";
                args.push(build_fts5_query(&q));
                order =
                    "bm25(docs_fts,10,2,8,5,1), last_opened_ms DESC, open_count DESC, path".into();
            } else {
                let mut field_ranks = Vec::new();
                let mut terms = q.split_whitespace();
                for token in terms.by_ref().take(16) {
                    args.push(Some(format!("%{}%", escape_like(token))));
                    let fields: Vec<_> = MATCH_PRIORITY
                        .iter()
                        .map(|&(i, _)| FIELDS[i])
                        .map(|col| format!("f.{col} LIKE ?{} ESCAPE '\\'", args.len()))
                        .collect();
                    filter.push_str(&format!(" AND ({})", fields.join(" OR ")));
                    let rank = fields
                        .iter()
                        .enumerate()
                        .map(|(i, predicate)| format!(" WHEN {predicate} THEN {i}"))
                        .collect::<String>();
                    field_ranks.push(format!("(CASE{rank} END)"));
                }
                // SQLite LIKE folds ASCII only. Keep duplicates as separate ranking terms.
                remaining.extend(terms.map(str::to_ascii_lowercase));
                let rank = field_ranks.join("+");
                let ties = "last_opened_ms DESC, open_count DESC, path";
                if remaining.is_empty() {
                    order = format!("{rank}, {ties}");
                } else {
                    extra_rank = format!(", {rank}");
                    order = ties.to_owned();
                }
            }
        }
        let conn = self.pool.read_conn()?;
        let source = if tokens.is_empty() {
            "SELECT d.path,d.file_name,d.title FROM docs d".to_owned()
        } else {
            format!("SELECT d.path,d.file_name,d.title,f.file_name,f.dir_path,f.title,f.headings,f.body_text{extra_rank}
             FROM docs d JOIN docs_fts f ON f.rowid=d.id")
        };
        let sql = format!("{source} WHERE {filter} ORDER BY {order}");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(args))?;
        let mut hits = Vec::new();
        let mut ranked = Vec::new();
        let mut seen = HashSet::new();
        while let Some(row) = rows.next()? {
            let path = stored_path(row)?;
            if !area.accepts(&path) {
                continue;
            }
            let mut score = 0;
            if !remaining.is_empty() {
                let fields = MATCH_PRIORITY
                    .iter()
                    .map(|&(i, _)| Ok(row.get_ref(i + 3)?.as_str()?.to_ascii_lowercase()))
                    .collect::<Result<Vec<_>>>()?;
                let Some(rest) = remaining
                    .iter()
                    .map(|t| fields.iter().position(|s| s.contains(t)))
                    .sum::<Option<usize>>()
                else {
                    continue;
                };
                score = row.get::<_, u32>(8)? as usize + rest;
            }
            let file_name: String = row.get(1)?;
            let title: String = row.get(2)?;
            let mut kind = MatchKind::Recent;
            let mut snippet = build_contextual_snippet(&title, "", 120);
            for (i, field_kind) in MATCH_PRIORITY {
                if tokens.is_empty() {
                    break;
                }
                let field = row.get_ref(i + 3)?.as_str()?;
                let lower = field.to_lowercase();
                if tokens.iter().any(|t| lower.contains(t)) {
                    kind = field_kind;
                    snippet = build_contextual_snippet(field, &q, 120);
                    break;
                }
            }
            let hit = SearchHit {
                path,
                file_name,
                title,
                snippet,
                match_kind: kind,
            };
            if !remaining.is_empty() {
                ranked.push((score, hit));
                continue;
            }
            seen.insert(hit.path.clone());
            hits.push(hit);
            if hits.len() == limit {
                return Ok(hits);
            }
        }
        if !remaining.is_empty() {
            ranked.sort_by_key(|&(score, _)| score);
            return Ok(ranked.into_iter().take(limit).map(|(_, hit)| hit).collect());
        }
        if !q.is_empty() {
            let mut stmt = conn.prepare(&format!(
                "SELECT d.path,d.file_name,d.title,f.file_name,f.dir_path
                FROM docs d JOIN docs_fts f ON f.rowid=d.id WHERE {DIRECTORY} ORDER BY {RECENT}"
            ))?;
            let mut rows = stmt.query(dir)?;
            let mut candidates = Vec::new();
            let mut names: Vec<String> = Vec::new();
            while let Some(row) = rows.next()? {
                let path = stored_path(row)?;
                if seen.contains(&path) || !area.accepts(&path) {
                    continue;
                }
                let name: String = row.get(3)?;
                names.push(name.clone());
                names.push(format!(
                    "{}{MAIN_SEPARATOR}{name}",
                    row.get_ref(4)?.as_str()?
                ));
                candidates.push(SearchHit {
                    path,
                    file_name: row.get(1)?,
                    title: row.get(2)?,
                    snippet: String::new(),
                    match_kind: MatchKind::Fuzzy,
                });
                if candidates.len() == 2048 {
                    break;
                }
            }
            let cfg = frizbee::Config {
                max_typos: Some(1),
                ..Default::default()
            };
            for m in frizbee::Matcher::new(q.as_str(), &cfg).match_list(&names) {
                let matched = m.index as usize;
                let hit = &candidates[matched / 2];
                if area.accepts(&hit.path) && seen.insert(hit.path.clone()) {
                    let mut hit = hit.clone();
                    hit.snippet = build_contextual_snippet(&names[matched], &q, 120);
                    hits.push(hit);
                    if hits.len() == limit {
                        break;
                    }
                }
            }
        }
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_extraction_loses_to_a_newer_save_and_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.docx");
        ops::import_md_str("old contents", &path).unwrap();
        let path = path.canonicalize().unwrap();
        let index = DocIndex::open_in_memory().unwrap();
        let stamp = Stamp::read(&path).unwrap();
        let mut queue = vec![PendingFile {
            content: Content::extract(&path, stamp),
            path: path.clone(),
            stamp,
            old: None,
        }];

        ops::import_md_str("replacement manuscript", &path).unwrap();
        index.upsert_file(&path).unwrap();
        index.record_open(&path).unwrap();
        assert_eq!(index.commit_scan(&mut queue).unwrap(), 0);
        assert_eq!(
            index.search("manuscript", None, 1).unwrap()[0].match_kind,
            MatchKind::Body
        );
        let opens: i64 = index
            .pool
            .write_conn()
            .query_row("SELECT open_count FROM docs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(opens, 1);
    }
}
