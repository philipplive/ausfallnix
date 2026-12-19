//! Pause, Tags und Abhängigkeiten gibt es für Gruppen, Geräte und Sensoren gleich. Die Arbeit machen
//! `pause`, `resume`, `get_tags`, `put_tags`, `get_dependencies` und `put_dependencies`; hier entsteht
//! pro Art ein dünner Handler mit eigenem Pfad, damit jede Route einzeln beschrieben ist.

use super::*;

macro_rules! per_kind {
    ($name:ident, $kind:expr, $seg:literal, $tag:literal, $the:literal, $of:literal) => {
        utoipa_axum::paste! {
            #[utoipa::path(
                post,
                path = concat!("/", $seg, "/{id}/pause"),
                tag = $tag,
                summary = concat!($the, " pausieren"),
                description = "Pausiert auch alles darunter. Pausierte Sensoren werden nicht geprüft und lösen keine \
                               Benachrichtigungen aus. Mit `until` oder `duration_seconds` endet die Pause von selbst.",
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                request_body(content = Option<PauseReq>, description = "Optional; ein leerer Body pausiert ohne Ende und ohne Grund"),
                responses(
                    (status = 204, description = "Pausiert"),
                    (status = 400, description = "Ungültige Angaben", body = ErrorBody),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                )
            )]
            pub async fn [<pause_ $name>](
                st: State<AppState>,
                c: Extension<Caller>,
                id: Path<i64>,
                body: Bytes,
            ) -> ApiResult<StatusCode> {
                pause(st, c, id, body, $kind).await
            }

            #[utoipa::path(
                post,
                path = concat!("/", $seg, "/{id}/resume"),
                tag = $tag,
                summary = concat!("Pause ", $of, " aufheben"),
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                responses(
                    (status = 204, description = "Pause aufgehoben"),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                )
            )]
            pub async fn [<resume_ $name>](st: State<AppState>, c: Extension<Caller>, id: Path<i64>) -> ApiResult<StatusCode> {
                resume(st, c, id, $kind).await
            }

            #[utoipa::path(
                get,
                path = concat!("/", $seg, "/{id}/tags"),
                tag = $tag,
                summary = concat!("Tags ", $of),
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                responses(
                    (status = 200, description = "Tags, alphabetisch", body = Vec<String>),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                )
            )]
            pub async fn [<get_tags_ $name>](st: State<AppState>, id: Path<i64>) -> ApiResult<Json<Vec<String>>> {
                get_tags(st, id, $kind).await
            }

            #[utoipa::path(
                put,
                path = concat!("/", $seg, "/{id}/tags"),
                tag = $tag,
                summary = concat!("Tags ", $of, " setzen"),
                description = "Ersetzt alle Tags. Sie werden kleingeschrieben, leere und doppelte entfallen.",
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                request_body = Vec<String>,
                responses(
                    (status = 200, description = "Die gespeicherten Tags", body = Vec<String>),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                )
            )]
            pub async fn [<put_tags_ $name>](
                st: State<AppState>,
                c: Extension<Caller>,
                id: Path<i64>,
                body: Json<Vec<String>>,
            ) -> ApiResult<Json<Vec<String>>> {
                put_tags(st, c, id, body, $kind).await
            }

            #[utoipa::path(
                get,
                path = concat!("/", $seg, "/{id}/dependencies"),
                tag = $tag,
                summary = concat!("Abhängigkeiten ", $of),
                description = "Ist einer der Sensoren, von denen das Objekt abhängt, `down` oder pausiert, wird es mit \
                               allem darunter pausiert.",
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                responses(
                    (status = 200, description = "Abhängigkeiten mit aktuellem Status", body = Dependencies),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                )
            )]
            pub async fn [<get_dependencies_ $name>](st: State<AppState>, id: Path<i64>) -> ApiResult<Json<Dependencies>> {
                get_dependencies(st, id, $kind).await
            }

            #[utoipa::path(
                put,
                path = concat!("/", $seg, "/{id}/dependencies"),
                tag = $tag,
                summary = concat!("Abhängigkeiten ", $of, " setzen"),
                description = "Ersetzt alle direkten Abhängigkeiten.",
                params(("id" = i64, Path, description = concat!("ID ", $of))),
                request_body = DependenciesReq,
                responses(
                    (status = 204, description = "Gespeichert"),
                    (status = 400, description = "Zyklische Abhängigkeit, oder ein Sensor hängt von sich selbst ab", body = ErrorBody),
                    (status = 404, description = "Nicht gefunden", body = ErrorBody),
                    (status = 409, description = "Einer der Sensoren existiert nicht", body = ErrorBody),
                )
            )]
            pub async fn [<put_dependencies_ $name>](
                st: State<AppState>,
                c: Extension<Caller>,
                id: Path<i64>,
                body: Json<DependenciesReq>,
            ) -> ApiResult<StatusCode> {
                put_dependencies(st, c, id, body, $kind).await
            }
        }
    };
}

per_kind!(group, ObjectKind::Group, "groups", "Gruppen", "Gruppe", "der Gruppe");
per_kind!(device, ObjectKind::Device, "devices", "Geräte", "Gerät", "des Geräts");
per_kind!(sensor, ObjectKind::Sensor, "sensors", "Sensoren", "Sensor", "des Sensors");
