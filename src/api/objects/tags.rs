//! Tags

use super::*;

pub async fn get_tags(State(st): State<AppState>, Path(id): Path<i64>, kind: ObjectKind) -> ApiResult<Json<Vec<String>>> {
    ensure_object(&st.pool, kind, id).await?;
    let tags = sqlx::query_scalar("SELECT tag FROM tags WHERE object_kind = $1::object_kind AND object_id = $2 ORDER BY tag")
        .bind(kind.as_str())
        .bind(id)
        .fetch_all(&st.pool)
        .await?;
    Ok(Json(tags))
}

pub async fn put_tags(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Json(tags): Json<Vec<String>>,
    kind: ObjectKind,
) -> ApiResult<Json<Vec<String>>> {
    ensure_object(&st.pool, kind, id).await?;
    let mut tags: Vec<String> = tags.into_iter().map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect();
    tags.sort();
    tags.dedup();
    let mut tx = st.pool.begin().await?;
    sqlx::query("DELETE FROM tags WHERE object_kind = $1::object_kind AND object_id = $2")
        .bind(kind.as_str())
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO tags (object_kind, object_id, tag) SELECT $1::object_kind, $2, unnest($3::text[])")
        .bind(kind.as_str())
        .bind(id)
        .bind(&tags)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.pool, &c, "tags", kind.as_str(), Some(id), json!(tags)).await;
    Ok(Json(tags))
}
