//! Embedded SQLite persistence: tracks, analysis (beat grids, waveform peaks), playlists,
//! transition curves and the Smart Reorder undo snapshot.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

use crate::analyzer::{AnalysisResult, VocalEnvelope};
use crate::api::TransitionSpec;
use crate::metadata::TrackMetadata;

const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tracks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL DEFAULT '',
    artist TEXT NOT NULL DEFAULT '',
    album TEXT NOT NULL DEFAULT '',
    duration_secs REAL NOT NULL DEFAULT 0,
    codec TEXT NOT NULL DEFAULT '',
    bitrate_kbps INTEGER NOT NULL DEFAULT 0,
    sample_rate INTEGER NOT NULL DEFAULT 0,
    channels INTEGER NOT NULL DEFAULT 0,
    cover_path TEXT,
    file_size INTEGER NOT NULL DEFAULT 0,
    mtime INTEGER NOT NULL DEFAULT 0,
    added_at INTEGER NOT NULL DEFAULT 0,
    analyzed INTEGER NOT NULL DEFAULT 0,
    analysis_error TEXT,
    bpm REAL NOT NULL DEFAULT 0,
    beat_period REAL NOT NULL DEFAULT 0,
    first_beat REAL NOT NULL DEFAULT 0,
    downbeat_phase INTEGER NOT NULL DEFAULT 0,
    grid_confidence REAL NOT NULL DEFAULT 0,
    camelot TEXT NOT NULL DEFAULT '',
    key_name TEXT NOT NULL DEFAULT '',
    key_confidence REAL NOT NULL DEFAULT 0,
    loudness_db REAL NOT NULL DEFAULT -12
);
CREATE TABLE IF NOT EXISTS track_beats (
    track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    beats BLOB NOT NULL,
    downbeats BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS track_peaks (
    track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    rate REAL NOT NULL,
    low BLOB NOT NULL,
    mid BLOB NOT NULL,
    high BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS track_vocals (
    track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    rate REAL NOT NULL,
    vocal BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    mix_enabled INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS playlist_tracks (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    PRIMARY KEY (playlist_id, position)
);
CREATE INDEX IF NOT EXISTS playlist_tracks_track ON playlist_tracks(track_id);
CREATE TABLE IF NOT EXISTS transitions (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    from_track INTEGER NOT NULL,
    to_track INTEGER NOT NULL,
    spec TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, from_track, to_track)
);
CREATE TABLE IF NOT EXISTS playlist_trims (
    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    start_secs REAL NOT NULL,
    end_secs REAL NOT NULL,
    PRIMARY KEY (playlist_id, track_id)
);
CREATE TABLE IF NOT EXISTS playlist_undo (
    playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
    track_ids TEXT NOT NULL
);
"#;

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn f64s_to_blob(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn blob_to_f64s(b: &[u8]) -> Vec<f64> {
    b.as_chunks::<8>().0.iter().map(|c| f64::from_le_bytes(*c)).collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackRow {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub cover_path: Option<String>,
    pub file_size: i64,
    pub mtime: i64,
    pub added_at: i64,
    pub analyzed: bool,
    pub analysis_error: Option<String>,
    pub bpm: f64,
    pub beat_period: f64,
    pub first_beat: f64,
    pub downbeat_phase: u32,
    pub grid_confidence: f64,
    pub camelot: String,
    pub key_name: String,
    pub key_confidence: f64,
    pub loudness_db: f64,
}

const TRACK_COLUMNS: &str = "id, path, title, artist, album, duration_secs, codec, bitrate_kbps, sample_rate, \
    channels, cover_path, file_size, mtime, added_at, analyzed, analysis_error, bpm, beat_period, first_beat, \
    downbeat_phase, grid_confidence, camelot, key_name, key_confidence, loudness_db";

fn track_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        id: r.get(0)?,
        path: r.get(1)?,
        title: r.get(2)?,
        artist: r.get(3)?,
        album: r.get(4)?,
        duration_secs: r.get(5)?,
        codec: r.get(6)?,
        bitrate_kbps: r.get::<_, i64>(7)? as u32,
        sample_rate: r.get::<_, i64>(8)? as u32,
        channels: r.get::<_, i64>(9)? as u32,
        cover_path: r.get(10)?,
        file_size: r.get(11)?,
        mtime: r.get(12)?,
        added_at: r.get(13)?,
        analyzed: r.get::<_, i64>(14)? == 1,
        analysis_error: r.get(15)?,
        bpm: r.get(16)?,
        beat_period: r.get(17)?,
        first_beat: r.get(18)?,
        downbeat_phase: r.get::<_, i64>(19)? as u32,
        grid_confidence: r.get(20)?,
        camelot: r.get(21)?,
        key_name: r.get(22)?,
        key_confidence: r.get(23)?,
        loudness_db: r.get(24)?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeaksRow {
    pub rate: f64,
    pub low: Vec<u8>,
    pub mid: Vec<u8>,
    pub high: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRow {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub mix_enabled: bool,
    pub track_count: u32,
    pub can_undo_reorder: bool,
    /// Custom artwork; `None` means "use the first songs' covers".
    pub cover_path: Option<String>,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let conn = Connection::open(path).with_context(|| format!("open database {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Db> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Db> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Self::migrate(&conn)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Db { conn })
    }

    /// Upgrade databases created by older versions in place.
    fn migrate(conn: &Connection) -> Result<()> {
        let columns: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(playlists)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if !columns.iter().any(|c| c == "cover_path") {
            conn.execute("ALTER TABLE playlists ADD COLUMN cover_path TEXT", [])?;
        }
        Ok(())
    }

    // -------------------------------------------------------------------------------- tracks

    /// Insert or refresh a track's tag metadata. Returns `(id, needs_analysis)`; a file whose size
    /// or modification time changed is re-analysed.
    pub fn upsert_track(&self, path: &str, meta: &TrackMetadata, file_size: i64, mtime: i64) -> Result<(i64, bool)> {
        let existing: Option<(i64, i64, i64, i64)> = self
            .conn
            .query_row(
                "SELECT id, file_size, mtime, analyzed FROM tracks WHERE path = ?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        match existing {
            Some((id, size, mt, analyzed)) => {
                let changed = size != file_size || mt != mtime;
                self.conn.execute(
                    "UPDATE tracks SET title=?2, artist=?3, album=?4, bitrate_kbps=?5, sample_rate=?6, channels=?7,
                     cover_path=?8 WHERE id=?1",
                    params![
                        id,
                        meta.title,
                        meta.artist,
                        meta.album,
                        meta.bitrate_kbps,
                        meta.sample_rate,
                        meta.channels,
                        meta.cover_path
                    ],
                )?;
                if changed {
                    // The file itself changed: refresh container facts and analyse again.
                    self.conn.execute(
                        "UPDATE tracks SET codec=?2, duration_secs=?3, file_size=?4, mtime=?5, analyzed=0,
                         analysis_error=NULL WHERE id=?1",
                        params![id, meta.codec, meta.duration_secs, file_size, mtime],
                    )?;
                }
                Ok((id, changed || analyzed == 0))
            }
            None => {
                self.conn.execute(
                    "INSERT INTO tracks (path, title, artist, album, duration_secs, codec, bitrate_kbps, sample_rate,
                     channels, cover_path, file_size, mtime, added_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        path,
                        meta.title,
                        meta.artist,
                        meta.album,
                        meta.duration_secs,
                        meta.codec,
                        meta.bitrate_kbps,
                        meta.sample_rate,
                        meta.channels,
                        meta.cover_path,
                        file_size,
                        mtime,
                        now_secs()
                    ],
                )?;
                Ok((self.conn.last_insert_rowid(), true))
            }
        }
    }

    pub fn track(&self, id: i64) -> Result<Option<TrackRow>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {TRACK_COLUMNS} FROM tracks WHERE id = ?1"), params![id], track_from_row)
            .optional()?)
    }

    pub fn tracks(&self) -> Result<Vec<TrackRow>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {TRACK_COLUMNS} FROM tracks ORDER BY artist COLLATE NOCASE, title COLLATE NOCASE"))?;
        let rows = stmt.query_map([], track_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn tracks_by_ids(&self, ids: &[i64]) -> Result<Vec<TrackRow>> {
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            if let Some(t) = self.track(id)? {
                out.push(t);
            }
        }
        Ok(out)
    }

    pub fn tracks_needing_analysis(&self) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare("SELECT id, path FROM tracks WHERE analyzed = 0 ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn save_analysis(&mut self, id: i64, a: &AnalysisResult, codec: Option<&str>) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE tracks SET analyzed=1, analysis_error=NULL, duration_secs=?2, bpm=?3, beat_period=?4,
             first_beat=?5, downbeat_phase=?6, grid_confidence=?7, camelot=?8, key_name=?9, key_confidence=?10,
             loudness_db=?11, codec=COALESCE(?12, codec) WHERE id=?1",
            params![
                id,
                a.duration_secs,
                a.grid.bpm,
                a.grid.period,
                a.grid.first_beat,
                a.grid.downbeat_phase as i64,
                a.grid.confidence as f64,
                a.key.camelot,
                a.key.name,
                a.key.confidence as f64,
                a.loudness_db,
                codec
            ],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO track_beats (track_id, beats, downbeats) VALUES (?1, ?2, ?3)",
            params![id, f64s_to_blob(&a.grid.beats), f64s_to_blob(&a.grid.downbeats)],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO track_peaks (track_id, rate, low, mid, high) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, a.peaks.rate, a.peaks.low, a.peaks.mid, a.peaks.high],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO track_vocals (track_id, rate, vocal) VALUES (?1, ?2, ?3)",
            params![id, a.vocal.rate, a.vocal.values],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store a vocal envelope computed for a track analysed before vocals were detected.
    pub fn save_vocals(&self, id: i64, v: &VocalEnvelope) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO track_vocals (track_id, rate, vocal) VALUES (?1, ?2, ?3)",
            params![id, v.rate, v.values],
        )?;
        Ok(())
    }

    pub fn vocals(&self, id: i64) -> Result<Option<VocalEnvelope>> {
        Ok(self
            .conn
            .query_row("SELECT rate, vocal FROM track_vocals WHERE track_id=?1", params![id], |r| {
                Ok(VocalEnvelope { rate: r.get(0)?, values: r.get(1)? })
            })
            .optional()?)
    }

    /// Analysed tracks among `ids` that have no vocal envelope yet, with their paths.
    pub fn missing_vocals(&self, ids: &[i64]) -> Result<Vec<(i64, String)>> {
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare(
            "SELECT t.path FROM tracks t LEFT JOIN track_vocals v ON v.track_id = t.id \
             WHERE t.id=?1 AND t.analyzed=1 AND v.track_id IS NULL",
        )?;
        for &id in ids {
            if let Some(path) = stmt.query_row(params![id], |r| r.get::<_, String>(0)).optional()? {
                out.push((id, path));
            }
        }
        Ok(out)
    }

    pub fn save_analysis_error(&self, id: i64, error: &str) -> Result<()> {
        self.conn
            .execute("UPDATE tracks SET analyzed=2, analysis_error=?2 WHERE id=?1", params![id, error])?;
        Ok(())
    }

    pub fn mark_for_reanalysis(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE tracks SET analyzed=0, analysis_error=NULL WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn peaks(&self, id: i64) -> Result<Option<PeaksRow>> {
        Ok(self
            .conn
            .query_row("SELECT rate, low, mid, high FROM track_peaks WHERE track_id=?1", params![id], |r| {
                Ok(PeaksRow { rate: r.get(0)?, low: r.get(1)?, mid: r.get(2)?, high: r.get(3)? })
            })
            .optional()?)
    }

    pub fn beats(&self, id: i64) -> Result<Option<(Vec<f64>, Vec<f64>)>> {
        Ok(self
            .conn
            .query_row("SELECT beats, downbeats FROM track_beats WHERE track_id=?1", params![id], |r| {
                let b: Vec<u8> = r.get(0)?;
                let d: Vec<u8> = r.get(1)?;
                Ok((blob_to_f64s(&b), blob_to_f64s(&d)))
            })
            .optional()?)
    }

    /// Remove a track from the library and close the gaps it leaves in playlists.
    pub fn delete_track(&mut self, id: i64) -> Result<()> {
        let playlists: Vec<i64> = {
            let mut stmt = self.conn.prepare("SELECT DISTINCT playlist_id FROM playlist_tracks WHERE track_id=?1")?;
            let rows = stmt.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut remaining = Vec::new();
        for &pid in &playlists {
            let ids: Vec<i64> = self.playlist_track_ids(pid)?.into_iter().filter(|&t| t != id).collect();
            remaining.push((pid, ids));
        }
        self.conn.execute("DELETE FROM tracks WHERE id=?1", params![id])?;
        for (pid, ids) in remaining {
            self.set_playlist_tracks(pid, &ids)?;
        }
        Ok(())
    }

    // ----------------------------------------------------------------------------- playlists

    pub fn create_playlist(&self, name: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO playlists (name, created_at, mix_enabled) VALUES (?1, ?2, 1)",
            params![name, now_secs()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        self.conn.execute("UPDATE playlists SET name=?2 WHERE id=?1", params![id, name])?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM playlists WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn set_playlist_cover(&self, id: i64, cover_path: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE playlists SET cover_path=?2 WHERE id=?1", params![id, cover_path])?;
        Ok(())
    }

    // ---------------------------------------------------------------------------------- trims

    /// Play only `start..end` seconds of a track inside this playlist.
    pub fn set_trim(&self, playlist_id: i64, track_id: i64, start: f64, end: f64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO playlist_trims (playlist_id, track_id, start_secs, end_secs) VALUES (?1, ?2, ?3, ?4)",
            params![playlist_id, track_id, start, end],
        )?;
        Ok(())
    }

    pub fn clear_trim(&self, playlist_id: i64, track_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM playlist_trims WHERE playlist_id=?1 AND track_id=?2",
            params![playlist_id, track_id],
        )?;
        Ok(())
    }

    pub fn trims(&self, playlist_id: i64) -> Result<std::collections::HashMap<i64, (f64, f64)>> {
        let mut stmt = self.conn.prepare("SELECT track_id, start_secs, end_secs FROM playlist_trims WHERE playlist_id=?1")?;
        let rows = stmt
            .query_map(params![playlist_id], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, f64>(1)?, r.get::<_, f64>(2)?))))?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        Ok(rows)
    }

    pub fn set_mix_enabled(&self, id: i64, enabled: bool) -> Result<()> {
        self.conn.execute("UPDATE playlists SET mix_enabled=?2 WHERE id=?1", params![id, enabled])?;
        Ok(())
    }

    fn playlist_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PlaylistRow> {
        Ok(PlaylistRow {
            id: r.get(0)?,
            name: r.get(1)?,
            created_at: r.get(2)?,
            mix_enabled: r.get::<_, i64>(3)? != 0,
            track_count: r.get::<_, i64>(4)? as u32,
            can_undo_reorder: r.get::<_, i64>(5)? != 0,
            cover_path: r.get(6)?,
        })
    }

    const PLAYLIST_SELECT: &'static str = "SELECT p.id, p.name, p.created_at, p.mix_enabled,
        (SELECT COUNT(*) FROM playlist_tracks pt WHERE pt.playlist_id = p.id),
        EXISTS(SELECT 1 FROM playlist_undo u WHERE u.playlist_id = p.id),
        p.cover_path
        FROM playlists p";

    pub fn playlists(&self) -> Result<Vec<PlaylistRow>> {
        let mut stmt = self.conn.prepare(&format!("{} ORDER BY p.created_at, p.id", Self::PLAYLIST_SELECT))?;
        let rows = stmt.query_map([], Self::playlist_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn playlist(&self, id: i64) -> Result<Option<PlaylistRow>> {
        Ok(self
            .conn
            .query_row(&format!("{} WHERE p.id = ?1", Self::PLAYLIST_SELECT), params![id], Self::playlist_from_row)
            .optional()?)
    }

    pub fn playlist_track_ids(&self, id: i64) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare("SELECT track_id FROM playlist_tracks WHERE playlist_id=?1 ORDER BY position")?;
        let rows = stmt.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn set_playlist_tracks(&mut self, id: i64, track_ids: &[i64]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM playlist_tracks WHERE playlist_id=?1", params![id])?;
        {
            let mut stmt = tx.prepare("INSERT INTO playlist_tracks (playlist_id, position, track_id) VALUES (?1, ?2, ?3)")?;
            for (pos, tid) in track_ids.iter().enumerate() {
                stmt.execute(params![id, pos as i64, tid])?;
            }
        }
        // Trims belong to playlist entries: drop those of tracks no longer in the playlist.
        tx.execute(
            "DELETE FROM playlist_trims WHERE playlist_id=?1
             AND track_id NOT IN (SELECT track_id FROM playlist_tracks WHERE playlist_id=?1)",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Append tracks, skipping ones already in the playlist. Returns how many were added.
    pub fn add_tracks(&mut self, id: i64, track_ids: &[i64]) -> Result<usize> {
        let mut ids = self.playlist_track_ids(id)?;
        let before = ids.len();
        for &t in track_ids {
            if !ids.contains(&t) && self.track(t)?.is_some() {
                ids.push(t);
            }
        }
        let added = ids.len() - before;
        self.set_playlist_tracks(id, &ids)?;
        Ok(added)
    }

    pub fn remove_track_at(&mut self, id: i64, position: usize) -> Result<()> {
        let mut ids = self.playlist_track_ids(id)?;
        if position < ids.len() {
            ids.remove(position);
            self.set_playlist_tracks(id, &ids)?;
        }
        Ok(())
    }

    pub fn move_track(&mut self, id: i64, from: usize, to: usize) -> Result<()> {
        let mut ids = self.playlist_track_ids(id)?;
        if from < ids.len() {
            let t = ids.remove(from);
            ids.insert(to.min(ids.len()), t);
            self.set_playlist_tracks(id, &ids)?;
        }
        Ok(())
    }

    pub fn save_undo(&self, id: i64, track_ids: &[i64]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO playlist_undo (playlist_id, track_ids) VALUES (?1, ?2)",
            params![id, serde_json::to_string(track_ids)?],
        )?;
        Ok(())
    }

    pub fn clear_undo(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM playlist_undo WHERE playlist_id=?1", params![id])?;
        Ok(())
    }

    pub fn take_undo(&self, id: i64) -> Result<Option<Vec<i64>>> {
        let json: Option<String> = self
            .conn
            .query_row("SELECT track_ids FROM playlist_undo WHERE playlist_id=?1", params![id], |r| r.get(0))
            .optional()?;
        self.clear_undo(id)?;
        Ok(match json {
            Some(j) => Some(serde_json::from_str(&j)?),
            None => None,
        })
    }

    // ---------------------------------------------------------------------------- transitions

    pub fn save_transition(&self, playlist_id: i64, from: i64, to: i64, spec: &TransitionSpec) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO transitions (playlist_id, from_track, to_track, spec, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![playlist_id, from, to, serde_json::to_string(spec)?, now_secs()],
        )?;
        Ok(())
    }

    pub fn transition(&self, playlist_id: i64, from: i64, to: i64) -> Result<Option<TransitionSpec>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT spec FROM transitions WHERE playlist_id=?1 AND from_track=?2 AND to_track=?3",
                params![playlist_id, from, to],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match json {
            Some(j) => serde_json::from_str(&j).ok(),
            None => None,
        })
    }

    pub fn delete_transition(&self, playlist_id: i64, from: i64, to: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM transitions WHERE playlist_id=?1 AND from_track=?2 AND to_track=?3",
            params![playlist_id, from, to],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::{BeatGrid, KeyEstimate, WaveformPeaks};
    use crate::api::{CurveNode, DeckCurves, TransitionPreset};

    fn meta(title: &str) -> TrackMetadata {
        TrackMetadata {
            title: title.into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_secs: 200.0,
            codec: "MP3".into(),
            bitrate_kbps: 320,
            sample_rate: 44_100,
            channels: 2,
            cover_path: None,
        }
    }

    fn analysis() -> AnalysisResult {
        AnalysisResult {
            duration_secs: 201.5,
            grid: BeatGrid {
                bpm: 124.0,
                period: 60.0 / 124.0,
                first_beat: 0.12,
                beats: vec![0.12, 0.6, 1.08],
                downbeats: vec![0.12],
                downbeat_phase: 0,
                confidence: 0.8,
            },
            key: KeyEstimate { tonic: 9, minor: true, camelot: "8A".into(), name: "A minor".into(), confidence: 0.2 },
            peaks: WaveformPeaks { rate: 150.0, low: vec![1, 2, 3], mid: vec![4, 5, 6], high: vec![7, 8, 9] },
            loudness_db: -9.5,
            vocal: VocalEnvelope { rate: 10.0, values: vec![0, 128, 255] },
        }
    }

    #[test]
    fn track_crud_and_analysis_roundtrip() {
        let mut db = Db::open_in_memory().unwrap();
        let (id, needs) = db.upsert_track("/music/a.mp3", &meta("A"), 1000, 5).unwrap();
        assert!(needs);
        assert_eq!(db.tracks_needing_analysis().unwrap(), vec![(id, "/music/a.mp3".to_string())]);
        db.save_analysis(id, &analysis(), Some("MP3")).unwrap();
        let t = db.track(id).unwrap().unwrap();
        assert!(t.analyzed);
        assert_eq!(t.camelot, "8A");
        assert!((t.bpm - 124.0).abs() < 1e-12);
        assert!((t.duration_secs - 201.5).abs() < 1e-12);
        assert_eq!(db.peaks(id).unwrap().unwrap().mid, vec![4, 5, 6]);
        assert_eq!(db.vocals(id).unwrap().unwrap().values, vec![0, 128, 255]);
        assert!(db.missing_vocals(&[id]).unwrap().is_empty());
        assert_eq!(db.beats(id).unwrap().unwrap().0, vec![0.12, 0.6, 1.08]);
        // Unchanged file: no re-analysis. Changed mtime: re-analysis.
        let (same, needs) = db.upsert_track("/music/a.mp3", &meta("A2"), 1000, 5).unwrap();
        assert_eq!(same, id);
        assert!(!needs);
        assert_eq!(db.track(id).unwrap().unwrap().title, "A2");
        let (_, needs) = db.upsert_track("/music/a.mp3", &meta("A2"), 1000, 6).unwrap();
        assert!(needs);
        db.save_analysis_error(id, "boom").unwrap();
        assert_eq!(db.track(id).unwrap().unwrap().analysis_error.as_deref(), Some("boom"));
        db.delete_track(id).unwrap();
        assert!(db.track(id).unwrap().is_none());
        assert!(db.peaks(id).unwrap().is_none());
    }

    #[test]
    fn playlist_crud_reorder_and_undo() {
        let mut db = Db::open_in_memory().unwrap();
        let ids: Vec<i64> = (0..4).map(|i| db.upsert_track(&format!("/m/{i}.flac"), &meta(&format!("T{i}")), 1, 1).unwrap().0).collect();
        let pid = db.create_playlist("Friday").unwrap();
        assert_eq!(db.add_tracks(pid, &ids).unwrap(), 4);
        assert_eq!(db.add_tracks(pid, &ids[..2]).unwrap(), 0, "duplicates skipped");
        assert_eq!(db.playlist_track_ids(pid).unwrap(), ids);
        db.move_track(pid, 0, 3).unwrap();
        assert_eq!(db.playlist_track_ids(pid).unwrap(), vec![ids[1], ids[2], ids[3], ids[0]]);
        db.remove_track_at(pid, 1).unwrap();
        assert_eq!(db.playlist_track_ids(pid).unwrap(), vec![ids[1], ids[3], ids[0]]);
        db.save_undo(pid, &[ids[0], ids[1], ids[3]]).unwrap();
        assert!(db.playlist(pid).unwrap().unwrap().can_undo_reorder);
        assert_eq!(db.take_undo(pid).unwrap(), Some(vec![ids[0], ids[1], ids[3]]));
        assert_eq!(db.take_undo(pid).unwrap(), None);
        db.rename_playlist(pid, "Saturday").unwrap();
        db.set_mix_enabled(pid, false).unwrap();
        let p = db.playlist(pid).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.mix_enabled, p.track_count), ("Saturday", false, 3));
        // Deleting a track closes the gap.
        db.delete_track(ids[3]).unwrap();
        assert_eq!(db.playlist_track_ids(pid).unwrap(), vec![ids[1], ids[0]]);
        // Custom cover and trims.
        db.set_playlist_cover(pid, Some("/covers/p.jpg")).unwrap();
        assert_eq!(db.playlist(pid).unwrap().unwrap().cover_path.as_deref(), Some("/covers/p.jpg"));
        db.set_playlist_cover(pid, None).unwrap();
        assert!(db.playlist(pid).unwrap().unwrap().cover_path.is_none());
        db.set_trim(pid, ids[1], 12.5, 80.0).unwrap();
        assert_eq!(db.trims(pid).unwrap().get(&ids[1]), Some(&(12.5, 80.0)));
        db.move_track(pid, 0, 1).unwrap();
        assert_eq!(db.trims(pid).unwrap().len(), 1, "trims survive reordering");
        let pos = db.playlist_track_ids(pid).unwrap().iter().position(|&t| t == ids[1]).unwrap();
        db.remove_track_at(pid, pos).unwrap();
        assert!(db.trims(pid).unwrap().is_empty(), "trim removed with its entry");
        db.delete_playlist(pid).unwrap();
        assert!(db.playlists().unwrap().is_empty());
    }

    #[test]
    fn migrates_version_1_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite3");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, mix_enabled INTEGER NOT NULL DEFAULT 1);
                 INSERT INTO playlists (name, created_at) VALUES ('Old', 1);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let p = &db.playlists().unwrap()[0];
        assert_eq!(p.name, "Old");
        assert!(p.cover_path.is_none());
    }

    #[test]
    fn transition_curves_persist() {
        let db = Db::open_in_memory().unwrap();
        let a = db.upsert_track("/m/a.wav", &meta("a"), 1, 1).unwrap().0;
        let b = db.upsert_track("/m/b.wav", &meta("b"), 1, 1).unwrap().0;
        let pid = db.create_playlist("p").unwrap();
        let spec = TransitionSpec {
            bars: 16,
            preset: TransitionPreset::Custom,
            incoming_offset_beats: -3,
            outgoing: DeckCurves {
                volume: vec![CurveNode { x: 0.0, y: 1.0, step: true }, CurveNode { x: 0.5, y: 0.0, step: false }],
                eq: vec![],
                fx: vec![CurveNode { x: 0.25, y: 0.8, step: false }],
            },
            incoming: DeckCurves::default(),
            out_cue_beat: Some(321),
        };
        assert!(db.transition(pid, a, b).unwrap().is_none());
        db.save_transition(pid, a, b, &spec).unwrap();
        assert_eq!(db.transition(pid, a, b).unwrap(), Some(spec.clone()));
        let mut edited = spec;
        edited.bars = 4;
        db.save_transition(pid, a, b, &edited).unwrap();
        assert_eq!(db.transition(pid, a, b).unwrap().unwrap().bars, 4);
        db.delete_transition(pid, a, b).unwrap();
        assert!(db.transition(pid, a, b).unwrap().is_none());
    }
}
