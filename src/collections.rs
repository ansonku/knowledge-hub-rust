//! 集合（分類）的樹狀結構。

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

struct Collection {
    id: Uuid,
    name: String,
    color: String,
    parent: Option<Uuid>,
}

/// 全部的集合，依設定的順序；數量不多，所以一次讀完。
pub struct Collections {
    rows: Vec<Collection>,
    at: HashMap<Uuid, usize>,
}

impl Collections {
    pub async fn load(pool: &PgPool) -> sqlx::Result<Self> {
        let rows: Vec<(Uuid, String, String, Option<Uuid>)> =
            sqlx::query_as("SELECT id, name, color, parent_id FROM documents_category ORDER BY position, name, id").fetch_all(pool).await?;
        let rows: Vec<Collection> = rows.into_iter().map(|(id, name, color, parent)| Collection { id, name, color, parent }).collect();
        let at = rows.iter().enumerate().map(|(index, row)| (row.id, index)).collect();
        Ok(Collections { rows, at })
    }

    fn get(&self, id: Uuid) -> Option<&Collection> {
        self.at.get(&id).map(|&index| &self.rows[index])
    }

    /// 由上往下的路徑；`seen` 避免資料有循環時跑不完。
    fn ancestors(&self, id: Option<Uuid>) -> Vec<&Collection> {
        let (mut path, mut seen, mut next) = (Vec::new(), HashSet::new(), id);
        while let Some(row) = next.and_then(|id| self.get(id)) {
            if !seen.insert(row.id) {
                break;
            }
            path.push(row);
            next = row.parent;
        }
        path.reverse();
        path
    }

    pub fn path(&self, id: Option<Uuid>) -> Value {
        self.ancestors(id).into_iter().map(shown).collect()
    }

    pub fn one(&self, id: Option<Uuid>) -> Value {
        id.and_then(|id| self.get(id)).map_or(Value::Null, shown)
    }

    /// 這個集合和底下所有的集合。
    pub fn subtree(&self, id: Uuid) -> Vec<Uuid> {
        let mut found = vec![id];
        let mut next = 0;
        while next < found.len() {
            let current = found[next];
            next += 1;
            for row in &self.rows {
                if row.parent == Some(current) && !found.contains(&row.id) {
                    found.push(row.id);
                }
            }
        }
        found
    }

    /// 有文章的集合與它們的上層。`direct` 是每個集合直接包含的篇數。
    pub fn tree(&self, direct: &HashMap<Uuid, i64>) -> Value {
        let visible: HashSet<Uuid> = direct.keys().flat_map(|&id| self.ancestors(Some(id))).map(|row| row.id).collect();
        let mut nodes = Vec::new();
        self.walk(None, 0, direct, &visible, &mut nodes);
        Value::Array(nodes)
    }

    fn walk(
        &self,
        parent: Option<Uuid>,
        depth: usize,
        direct: &HashMap<Uuid, i64>,
        visible: &HashSet<Uuid>,
        nodes: &mut Vec<Value>,
    ) -> i64 {
        let mut total = 0;
        for row in self.rows.iter().filter(|row| row.parent == parent && visible.contains(&row.id)) {
            let own = direct.get(&row.id).copied().unwrap_or(0);
            let at = nodes.len();
            nodes.push(json!({
                "id": row.id, "name": row.name, "color": row.color, "parent": row.parent, "depth": depth, "article_count": own,
            }));
            let below = own + self.walk(Some(row.id), depth + 1, direct, visible, nodes);
            nodes[at]["total_count"] = json!(below);
            total += below;
        }
        total
    }
}

fn shown(row: &Collection) -> Value {
    json!({ "id": row.id, "name": row.name, "color": row.color })
}
