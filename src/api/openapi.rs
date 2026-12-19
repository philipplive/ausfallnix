//! OpenAPI-Beschreibung der REST-API (`GET /api/v1/openapi.json`).
//!
//! Die Routen und ihre Beschreibung entstehen gemeinsam: jeder Handler trägt `#[utoipa::path]`, und
//! `api_routes()` hängt ihn mit `routes!()` ein. Ein Handler ohne Beschreibung lässt sich so gar nicht
//! einhängen, und Pfad und Methode stehen nur an einer Stelle. Hier kommt dazu, was für alle gilt:
//! Titel und Version, die Anmeldung, die nötige Rolle pro Route und die Fehlerantworten.

use axum::http::Method;
use serde::Serialize;
use utoipa::openapi::path::{Operation, PathItem};
use utoipa::openapi::security::{ApiKey, ApiKeyValue, Http, HttpAuthScheme, SecurityScheme};
use utoipa::openapi::{Content, InfoBuilder, OpenApi, Ref, ResponseBuilder, SecurityRequirement, Server, Tag};
use utoipa::ToSchema;

use super::auth::required_role;

/// Fehlerantwort aller Routen
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    /// Meldung für Menschen (deutsch)
    #[schema(example = "Sensor nicht gefunden")]
    pub error: String,
}

/// Schlagworte in der Reihenfolge, in der die Dokumentation sie zeigt
const TAGS: [(&str, &str); 11] = [
    ("Übersicht", "Baum, Statusübersicht und Import"),
    ("Gruppen", "Gruppen bilden den Baum; ihre Einstellungen vererben sich auf Geräte und Sensoren"),
    ("Geräte", "Ein Gerät ist ein Host mit seinen Sensoren"),
    ("Sensoren", "Sensoren prüfen ein Ziel und liefern Status und Messwerte"),
    ("Kanäle", "Messwerte eines Sensors mit Einheit und Limits"),
    ("Daten", "Zeitreihen, Einzelergebnisse, Statuswechsel und Uptime"),
    ("Wartung", "Geplante Wartungsfenster: in dieser Zeit ist das Objekt pausiert"),
    ("Benachrichtigungen", "Webhooks, Regeln und das Protokoll der Zustellung"),
    ("API-Keys", "Zugänge für die API und die Weboberfläche"),
    ("SNMP", "Abfragen an ein Gerät mit den hinterlegten SNMP-Zugangsdaten"),
    ("System", "Zustand von Ausfallnix selbst"),
];

const DESCRIPTION: &str = "REST-API von Ausfallnix.\n\n\
    **Anmeldung:** jeder Request braucht einen API-Key, als `Authorization: Bearer <key>` oder im Header \
    `X-API-Key`.\n\n\
    **Rollen:** `read` (nur lesen) < `write` (Objekte, Limits, Pausen, Wartungsfenster ändern) < `admin` \
    (zusätzlich API-Keys, Benachrichtigungen und Audit-Log). Welche Rolle eine Route braucht, steht in ihrer \
    Beschreibung.\n\n\
    **Fehler:** Antworten ab 400 haben die Form `{\"error\": \"…\"}`.\n\n\
    **Geheimnisse:** Passwörter, SNMP-Zugangsdaten und Header-Werte verlassen den Server nur als `********`. \
    Wer die Maske unverändert zurückschickt, behält den gespeicherten Wert.";

/// Ergänzt die aus den Handlern gesammelte Beschreibung um alles, was für die ganze API gilt.
pub fn finish(mut doc: OpenApi) -> OpenApi {
    doc.info = InfoBuilder::new()
        .title("Ausfallnix API")
        .version(crate::VERSION)
        .description(Some(DESCRIPTION))
        .license(Some(utoipa::openapi::License::new("MIT")))
        .build();
    doc.servers = Some(vec![Server::new("/api/v1")]);
    doc.tags = Some(
        TAGS.iter()
            .map(|(name, description)| {
                let mut t = Tag::new(*name);
                t.description = Some((*description).to_string());
                t
            })
            .collect(),
    );

    let components = doc.components.get_or_insert_with(Default::default);
    components.add_security_scheme("bearer", SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)));
    components
        .add_security_scheme("api_key", SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key"))));
    doc.security = Some(vec![
        SecurityRequirement::new("bearer", Vec::<String>::new()),
        SecurityRequirement::new("api_key", Vec::<String>::new()),
    ]);

    for (path, item) in doc.paths.paths.iter_mut() {
        for (method, op) in operations(item) {
            describe(path, &method, op);
        }
    }
    doc
}

fn operations(item: &mut PathItem) -> Vec<(Method, &mut Operation)> {
    [
        (Method::GET, item.get.as_mut()),
        (Method::POST, item.post.as_mut()),
        (Method::PUT, item.put.as_mut()),
        (Method::PATCH, item.patch.as_mut()),
        (Method::DELETE, item.delete.as_mut()),
    ]
    .into_iter()
    .filter_map(|(m, op)| op.map(|op| (m, op)))
    .collect()
}

/// Nötige Rolle (aus derselben Funktion, die sie auch durchsetzt) und die Antworten der Anmeldung.
fn describe(path: &str, method: &Method, op: &mut Operation) {
    let role = required_role(method, path).as_str();
    let note = format!("Nötige Rolle: `{role}`");
    op.description = Some(match op.description.take() {
        Some(d) if !d.trim().is_empty() => format!("{d}\n\n{note}"),
        _ => note,
    });
    let error = |description: &str| {
        ResponseBuilder::new()
            .description(description)
            .content("application/json", Content::new(Some(Ref::from_schema_name("ErrorBody"))))
            .build()
    };
    let responses = &mut op.responses.responses;
    responses.entry("401".into()).or_insert_with(|| error("API-Key fehlt, ist ungültig oder widerrufen").into());
    responses
        .entry("403".into())
        .or_insert_with(|| error(&format!("Der API-Key hat nicht die Rolle `{role}`")).into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> OpenApi {
        finish(crate::api::api_routes().split_for_parts().1)
    }

    #[test]
    fn beschreibt_alle_routen() {
        let doc = doc();
        let mut ops = 0;
        for (path, item) in &doc.paths.paths {
            let mut item = item.clone();
            for (method, op) in operations(&mut item) {
                ops += 1;
                let at = format!("{method} {path}");
                assert!(op.summary.as_deref().is_some_and(|s| !s.trim().is_empty()), "{at}: Kurzbeschreibung fehlt");
                assert!(op.tags.as_ref().is_some_and(|t| t.len() == 1), "{at}: genau ein Schlagwort erwartet");
                let tag = &op.tags.as_ref().unwrap()[0];
                assert!(TAGS.iter().any(|(t, _)| t == tag), "{at}: unbekanntes Schlagwort '{tag}'");
                assert!(op.description.as_deref().is_some_and(|d| d.contains("Nötige Rolle")), "{at}: Rolle fehlt");
                assert!(op.responses.responses.contains_key("401"), "{at}: 401 fehlt");
                assert!(
                    op.responses.responses.keys().any(|s| s.starts_with('2')),
                    "{at}: keine Erfolgsantwort beschrieben"
                );
            }
        }
        // Ändert sich die Zahl, ist eine Route dazugekommen oder weggefallen: bewusst anpassen
        assert_eq!(ops, 72, "Anzahl beschriebener Routen");
    }

    #[test]
    fn rollen_stehen_in_der_beschreibung() {
        let doc = doc();
        let role = |path: &str, method: fn(&PathItem) -> &Option<Operation>| {
            let op = method(&doc.paths.paths[path]).clone().unwrap();
            op.description.unwrap()
        };
        assert!(role("/sensors", |i| &i.get).contains("`read`"));
        assert!(role("/sensors", |i| &i.post).contains("`write`"));
        assert!(role("/api-keys", |i| &i.get).contains("`admin`"));
        assert!(role("/devices/{id}/snmp/walk", |i| &i.get).contains("`write`"));
    }

    /// Schreibt das Dokument nach `$OPENAPI_OUT` (zum Ansehen): `OPENAPI_OUT=/tmp/x.json cargo test openapi`
    #[test]
    fn dokument_schreiben() {
        if let Ok(path) = std::env::var("OPENAPI_OUT") {
            std::fs::write(path, serde_json::to_string_pretty(&doc()).unwrap()).unwrap();
        }
    }

    #[test]
    fn dokument_ist_vollstaendig() {
        let doc = doc();
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["info"]["version"], crate::VERSION);
        assert_eq!(json["servers"][0]["url"], "/api/v1");
        let schemas = json["components"]["schemas"].as_object().unwrap();
        // Jeder Verweis auf ein Schema muss auflösbar sein
        fn refs(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(o) => {
                    if let Some(r) = o.get("$ref").and_then(|r| r.as_str()) {
                        out.push(r.to_string());
                    }
                    o.values().for_each(|x| refs(x, out));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
                _ => {}
            }
        }
        let mut all = Vec::new();
        refs(&json, &mut all);
        assert!(!all.is_empty());
        for r in all {
            let name = r.strip_prefix("#/components/schemas/").unwrap_or_else(|| panic!("unerwarteter Verweis {r}"));
            assert!(schemas.contains_key(name), "Schema '{name}' fehlt");
        }
    }
}
