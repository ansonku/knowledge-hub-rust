//! 比對臉和人物。對應 faces/matching.py。
//!
//! faces 服務在記憶體裡保留一份所有的向量，照 faces_facechange 更新；管理頁面自己不讀取向量。

use std::collections::{HashMap, HashSet};

use sqlx::{FromRow, PgPool};

use crate::faces::{Settings, dot, vector};

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Unnamed,
    Suggested,
    Confirmed,
    Ignored,
}

impl State {
    fn of(text: &str) -> State {
        match text {
            "suggested" => State::Suggested,
            "confirmed" => State::Confirmed,
            "ignored" => State::Ignored,
            _ => State::Unnamed,
        }
    }

    /// 還沒有人決定過，可以建議。
    fn is_open(self) -> bool {
        matches!(self, State::Unnamed | State::Suggested)
    }
}

pub struct Entry {
    vector: Vec<f32>,
    pub state: State,
    /// 夠清楚，而且是目前的模型做出來的。
    is_comparable: bool,
    rejected: HashSet<i64>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Suggestion {
    pub person: Option<i64>,
    pub score: Option<f64>,
    pub second: Option<f64>,
}

/// 讀到了什麼變化。
pub enum Changes {
    Nothing,
    /// 有人的平均向量變了，要重新建議。
    People,
}

#[derive(FromRow)]
struct FaceRow {
    id: i64,
    embedding: Vec<u8>,
    recognizer: String,
    state: String,
    usable: bool,
    rejected: Vec<i64>,
}

pub struct Index {
    pub recognizer: &'static str,
    pub faces: HashMap<i64, Entry>,
    people: HashMap<i64, Vec<f32>>,
    /// 已經讀到第幾筆變化。
    pub seen: i64,
}

/// 四位小數，和 Python 的 round() 相同。
fn rounded(score: f32) -> f64 {
    format!("{:.4}", f64::from(score)).parse().unwrap_or_default()
}

impl Index {
    /// 全部重新讀取：啟動時、換了模型或門檻，或有變化在讀到之前就被清掉。
    pub async fn load(pool: &PgPool, recognizer: &'static str) -> sqlx::Result<Index> {
        let seen: Option<i64> = sqlx::query_scalar("SELECT max(id) FROM faces_facechange").fetch_one(pool).await?;
        let mut index = Index { recognizer, faces: HashMap::new(), people: HashMap::new(), seen: seen.unwrap_or(0) };
        index.read_faces(pool, None).await?;
        index.read_people(pool, None).await?;
        Ok(index)
    }

    async fn read_faces(&mut self, pool: &PgPool, only: Option<&[i64]>) -> sqlx::Result<()> {
        let rows: Vec<FaceRow> = sqlx::query_as(
            "SELECT id, embedding, recognizer, state, usable, ARRAY(SELECT person_id FROM faces_facerejection WHERE face_id = f.id) AS rejected
             FROM faces_face f WHERE NOT manual AND ($1::bigint[] IS NULL OR id = ANY($1))",
        )
        .bind(only)
        .fetch_all(pool)
        .await?;
        only.unwrap_or(&[]).iter().for_each(|id| drop(self.faces.remove(id)));
        for row in rows {
            let entry = Entry {
                vector: vector(&row.embedding),
                state: State::of(&row.state),
                is_comparable: row.usable && row.recognizer == self.recognizer,
                rejected: row.rejected.into_iter().collect(),
            };
            self.faces.insert(row.id, entry);
        }
        Ok(())
    }

    async fn read_people(&mut self, pool: &PgPool, only: Option<&[i64]>) -> sqlx::Result<()> {
        let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT id, centroid FROM faces_person WHERE length(centroid) > 0 AND centroid_model = $1 AND ($2::bigint[] IS NULL OR id = ANY($2))",
        )
        .bind(self.recognizer)
        .bind(only)
        .fetch_all(pool)
        .await?;
        only.unwrap_or(&[]).iter().for_each(|id| drop(self.people.remove(id)));
        self.people.extend(rows.into_iter().map(|(id, centroid)| (id, vector(&centroid))));
        Ok(())
    }

    /// 讀取上次之後的變化。
    pub async fn catch_up(&mut self, pool: &PgPool) -> sqlx::Result<Changes> {
        type Row = (i64, String, Option<i64>, Option<i64>);
        let sql = "SELECT id, kind, face_id, person_id FROM faces_facechange WHERE id > $1 ORDER BY id LIMIT 50000";
        let rows: Vec<Row> = sqlx::query_as(sql).bind(self.seen).fetch_all(pool).await?;
        let Some(&(last, ..)) = rows.last() else { return Ok(Changes::Nothing) };
        let oldest: Option<i64> = sqlx::query_scalar("SELECT min(id) FROM faces_facechange").fetch_one(pool).await?;
        if rows.iter().any(|(_, kind, ..)| kind == "reset") || (self.seen > 0 && oldest.is_some_and(|oldest| oldest > self.seen + 1)) {
            *self = Index::load(pool, self.recognizer).await?;
            return Ok(Changes::People);
        }
        let faces: Vec<i64> = rows.iter().filter(|(_, kind, ..)| kind == "face").filter_map(|row| row.2).collect();
        let people: Vec<i64> = rows.iter().filter(|(_, kind, ..)| kind == "person").filter_map(|row| row.3).collect();
        self.read_faces(pool, Some(&faces)).await?;
        let before: Vec<_> = people.iter().map(|id| self.people.get(id).cloned()).collect();
        self.read_people(pool, Some(&people)).await?;
        self.seen = last;
        let is_same = people.iter().zip(&before).all(|(id, before)| self.people.get(id) == before.as_ref());
        Ok(if is_same { Changes::Nothing } else { Changes::People })
    }

    /// 這個向量大概是誰；要夠像，而且明顯比第二名像。
    pub fn suggest(&self, face: &[f32], rejected: &HashSet<i64>, settings: &Settings) -> Suggestion {
        let (mut best, mut second) = (None::<(i64, f32)>, None::<f32>);
        for (&person, centroid) in self.people.iter().filter(|(person, _)| !rejected.contains(person)) {
            let score = dot(centroid, face);
            if best.is_none_or(|(_, top)| score > top) {
                second = best.map(|(_, top)| top);
                best = Some((person, score));
            } else if second.is_none_or(|top| score > top) {
                second = Some(score);
            }
        }
        let Some((person, score)) = best else { return Suggestion::default() };
        let second = second.unwrap_or(0.0);
        if f64::from(score) >= settings.threshold && f64::from(score) - f64::from(second) >= settings.margin {
            Suggestion { person: Some(person), score: Some(rounded(score)), second: Some(rounded(second)) }
        } else {
            Suggestion::default()
        }
    }

    /// 還沒確認是這個人的臉，最像的在前面。
    pub fn similar(&self, person: i64, threshold: f64) -> Vec<(i64, f64)> {
        const MOST: usize = 500;
        let Some(centroid) = self.people.get(&person) else { return Vec::new() };
        let mut found: Vec<(i64, f32)> = self
            .faces
            .iter()
            .filter(|(_, face)| {
                face.is_comparable && !matches!(face.state, State::Ignored | State::Confirmed) && !face.rejected.contains(&person)
            })
            .map(|(&id, face)| (id, dot(&face.vector, centroid)))
            .filter(|&(_, score)| f64::from(score) >= threshold)
            .collect();
        found.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
        found.truncate(MOST);
        found.into_iter().map(|(id, score)| (id, rounded(score))).collect()
    }

    /// 重新建議每一張還沒決定的臉，只回傳和資料庫不同的。
    pub async fn refresh(&self, pool: &PgPool, settings: &Settings) -> sqlx::Result<Vec<(i64, Suggestion)>> {
        type Row = (i64, Option<i64>, Option<f64>);
        let sql = "SELECT id, suggested_person_id, suggested_score FROM faces_face WHERE state IN ('unnamed', 'suggested')";
        let stored: Vec<Row> = sqlx::query_as(sql).fetch_all(pool).await?;
        let changed = stored.into_iter().filter_map(|(id, person, score)| {
            let face = self.faces.get(&id).filter(|face| face.state.is_open())?;
            let new = if face.is_comparable { self.suggest(&face.vector, &face.rejected, settings) } else { Suggestion::default() };
            ((new.person, new.score) != (person, score)).then_some((id, new))
        });
        Ok(changed.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(threshold: f64, margin: f64) -> Settings {
        Settings { enabled: true, package: "buffalo_l".into(), threshold, margin, min_size: 50, paused: false }
    }

    fn index(people: &[(i64, [f32; 2])]) -> Index {
        let people = people.iter().map(|(id, vector)| (*id, vector.to_vec())).collect();
        Index { recognizer: "", faces: HashMap::new(), people, seen: 0 }
    }

    #[test]
    fn only_a_clear_winner_is_suggested() {
        let index = index(&[(1, [0.8, 0.6]), (2, [0.6, 0.8]), (3, [-1.0, 0.0])]);
        let face = [1.0, 0.0];
        let found = index.suggest(&face, &HashSet::new(), &settings(0.5, 0.05));
        assert_eq!(found, Suggestion { person: Some(1), score: Some(0.8), second: Some(0.6) });
        assert_eq!(index.suggest(&face, &HashSet::new(), &settings(0.5, 0.25)), Suggestion::default());
        assert_eq!(index.suggest(&face, &HashSet::new(), &settings(0.9, 0.05)), Suggestion::default());
        assert_eq!(index.suggest(&face, &HashSet::from([1]), &settings(0.5, 0.05)).person, Some(2));
        assert_eq!(index.suggest(&face, &HashSet::from([1, 2, 3]), &settings(0.0, 0.0)), Suggestion::default());
    }

    #[test]
    fn similar_faces_come_most_similar_first() {
        let mut index = index(&[(1, [1.0, 0.0])]);
        let mut add = |id, x: f32, state, rejected: &[i64]| {
            let entry = Entry { vector: vec![x, 0.0], state, is_comparable: true, rejected: rejected.iter().copied().collect() };
            index.faces.insert(id, entry);
        };
        add(1, 0.6, State::Unnamed, &[]);
        add(2, 0.9, State::Suggested, &[]);
        add(3, 0.95, State::Confirmed, &[]);
        add(4, 0.95, State::Ignored, &[]);
        add(5, 0.95, State::Unnamed, &[1]);
        add(6, 0.2, State::Unnamed, &[]);
        assert_eq!(index.similar(1, 0.5), [(2, 0.9), (1, 0.6)]);
        assert!(index.similar(9, 0.0).is_empty());
    }
}
