//! The connector's tools that add and edit budgets, sections and categories,
//! as the app's budget pages do (`GET /new-budget`, `POST /budget` and their
//! section and category twins). Like the app, they go through the budgets
//! repository, so they reach the user's items and their sharing group's.
//! Nothing here deletes.

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Map, Value};

use super::tools::{overwrites, ToolResult};
use crate::js::{num, Json, Obj};
use crate::server::logger;
use crate::server::postgres::models::MaskedUser;
use crate::filters;
use crate::server::postgres::database::shared_with;
use crate::server::postgres::models::{budget, category, section};
use crate::server::postgres::repositories::budgets::{
    create_budget, create_category, create_section, update_budget, update_category, update_section,
};
use crate::server::realtime::spawn_emit_to_sharing_group;

/// The most capacities one item takes.
const MAX_CAPACITIES: usize = 100;
/// The amount the app reads as no limit (its `MAX_FLOAT`); its negative is unlimited income.
const NO_LIMIT: f64 = 3.402823567e38;
/// The longest name, as the app's routes allow.
const MAX_NAME_CHARS: usize = 255;
const YEARS: std::ops::RangeInclusive<i32> = 1900..=9999;

/// A tool that adds something new each time it is called.
fn creates() -> Value {
    json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false })
}

/// The arguments both tools take for what an item holds.
fn field_properties() -> Map<String, Value> {
    let properties = json!({
        "name": { "type": "string", "maxLength": MAX_NAME_CHARS, "description": "Its name." },
        "iso_currency_code": { "type": "string", "pattern": "^[A-Z]{3}$", "description": "A budget's currency, such as USD. Budgets only." },
        "roll_over": { "type": "boolean", "description": "Whether what is left of a month carries into the next." },
        "roll_over_start_date": {
            "type": ["string", "null"],
            "format": "date",
            "description": "The first day roll_over counts from, YYYY-MM-DD; without one, nothing rolls over. null clears it.",
        },
        "capacities": {
            "type": "array",
            "maxItems": MAX_CAPACITIES,
            "description": "The planned amounts, replacing all it had: each a monthly amount in effect from active_from \
                (or from the start, without one) until the next. A negative amount is income; 3.402823567e38 (or its \
                negative) means no limit. synced makes a budget's or a section's amount the sum of its children's, and \
                its month is then ignored.",
            "items": {
                "type": "object",
                "properties": {
                    "month": { "type": "number", "description": "The amount per month." },
                    "active_from": { "type": ["string", "null"], "description": "The first day, YYYY-MM-DD; null or left out: from the start." },
                    "synced": { "type": "boolean", "description": "Budgets and sections only." },
                },
                "additionalProperties": false,
            },
        },
    });
    properties.as_object().cloned().unwrap_or_default()
}

/// What `tools/list` lists of these tools.
pub fn definitions() -> Vec<Value> {
    let kinds = json!(["budget", "section", "category"]);
    let mut create = Map::new();
    create.insert("kind".into(), json!({ "type": "string", "enum": kinds, "description": "What to add: a budget, a section in a budget, or a category in a section." }));
    create.insert(
        "parent_id".into(),
        json!({ "type": "string", "description": "For a section, the budget_id it goes in; for a category, the section_id. Not for a budget." }),
    );
    create.extend(field_properties());
    let mut update = Map::new();
    update.insert("kind".into(), json!({ "type": "string", "enum": kinds, "description": "What to change: a budget, a section or a category." }));
    update.insert("id".into(), json!({ "type": "string", "description": "Its budget_id, section_id or category_id from list_budgets." }));
    update.extend(field_properties());
    vec![
        json!({
            "name": "create_budget_item",
            "title": "Add a budget, section or category",
            "description": "Adds a budget, a section to a budget, or a category to a section, as the user can in the \
                app. Make only additions the user asked for. Fields left out take the app's defaults: no planned \
                amounts, no roll over, and for a budget USD. It answers with the new item's id and what it set.",
            "inputSchema": { "type": "object", "properties": create, "required": ["kind", "name"], "additionalProperties": false },
            "annotations": creates(),
        }),
        json!({
            "name": "update_budget_item",
            "title": "Change a budget, section or category",
            "description": "Changes a budget's, a section's or a category's name, planned amounts or roll over, or a budget's currency, as the \
                user can in the app. Make only changes the user asked for. Fields left out stay as they are; \
                capacities, when given, replace all the item had, so start from what list_budgets gives. It answers \
                with what it set.",
            "inputSchema": { "type": "object", "properties": update, "required": ["kind", "id"], "additionalProperties": false },
            "annotations": overwrites(),
        }),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Budget,
    Section,
    Category,
}

impl Kind {
    fn parse(arguments: &Map<String, Value>) -> Result<Kind, String> {
        match arguments.get("kind").and_then(Value::as_str) {
            Some("budget") => Ok(Kind::Budget),
            Some("section") => Ok(Kind::Section),
            Some("category") => Ok(Kind::Category),
            _ => Err("kind must be budget, section or category.".into()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Budget => "budget",
            Kind::Section => "section",
            Kind::Category => "category",
        }
    }

    fn id_key(self) -> &'static str {
        match self {
            Kind::Budget => "budget_id",
            Kind::Section => "section_id",
            Kind::Category => "category_id",
        }
    }

    /// The domain the app's open tabs re-sync on a change to this kind.
    fn domain(self) -> &'static str {
        match self {
            Kind::Budget => "budgets",
            Kind::Section => "sections",
            Kind::Category => "categories",
        }
    }

    /// The kind an item of this kind goes in.
    fn parent(self) -> Option<Kind> {
        match self {
            Kind::Budget => None,
            Kind::Section => Some(Kind::Budget),
            Kind::Category => Some(Kind::Section),
        }
    }

    fn not_found(self) -> String {
        format!("No {} has that id: use a {} from list_budgets.", self.label(), self.id_key())
    }
}

/// A day as `YYYY-MM-DD`, or as the app stores a capacity's, `YYYY-MM-DDT00:00:00`.
fn parse_day(text: &str) -> Option<NaiveDate> {
    let day = text.strip_suffix("T00:00:00").unwrap_or(text);
    if day.len() != 10 {
        return None;
    }
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok().filter(|date| YEARS.contains(&date.year()))
}

#[derive(Clone, Debug, PartialEq)]
struct CapacityInput {
    month: f64,
    active_from: Option<NaiveDate>,
    synced: bool,
}

impl CapacityInput {
    fn parse(value: &Value, kind: Kind) -> Result<CapacityInput, String> {
        let Value::Object(capacity) = value else { return Err("Each capacity must be an object.".into()) };
        if let Some(unknown) = capacity.keys().find(|key| !["month", "active_from", "synced"].contains(&key.as_str())) {
            return Err(format!("Unknown capacity field: {unknown}. A capacity takes month, active_from and synced."));
        }
        let synced = match capacity.get("synced") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(synced)) => *synced,
            Some(_) => return Err("A capacity's synced must be true or false.".into()),
        };
        if synced && kind == Kind::Category {
            return Err("Only a budget's or a section's capacity can be synced.".into());
        }
        let month = match capacity.get("month") {
            None | Some(Value::Null) if synced => 0.0,
            None | Some(Value::Null) => return Err("A capacity needs month, unless it is synced.".into()),
            Some(value) => value
                .as_f64()
                .filter(|month| month.is_finite() && month.abs() <= NO_LIMIT)
                .ok_or("A capacity's month must be a number from -3.402823567e38 to 3.402823567e38.")?,
        };
        let active_from = match capacity.get("active_from") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(parse_day(text).ok_or("A capacity's active_from must be a date as YYYY-MM-DD.")?),
            Some(_) => return Err("A capacity's active_from must be a date as YYYY-MM-DD.".into()),
        };
        Ok(CapacityInput { month, active_from, synced })
    }

    fn answer(&self) -> Value {
        json!({ "month": num(self.month), "active_from": self.active_from.map(|day| day.to_string()), "synced": self.synced })
    }
}

/// What an item holds, as the tools' arguments give it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Fields {
    name: Option<String>,
    iso_currency_code: Option<String>,
    roll_over: Option<bool>,
    roll_over_start_date: Option<Option<NaiveDate>>,
    capacities: Option<Vec<CapacityInput>>,
}

impl Fields {
    const ARGUMENTS: [&'static str; 5] = ["name", "iso_currency_code", "roll_over", "roll_over_start_date", "capacities"];

    fn parse(arguments: &Map<String, Value>, kind: Kind) -> Result<Fields, String> {
        let mut fields = Fields::default();
        match arguments.get("name") {
            None => {}
            Some(Value::String(name)) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("name must not be empty.".into());
                }
                if name.chars().count() > MAX_NAME_CHARS {
                    return Err(format!("name can be at most {MAX_NAME_CHARS} characters."));
                }
                fields.name = Some(name.to_string());
            }
            Some(_) => return Err("name must be a string.".into()),
        }
        match arguments.get("iso_currency_code") {
            None => {}
            Some(_) if kind != Kind::Budget => return Err("Only a budget has an iso_currency_code.".into()),
            Some(Value::String(code)) if code.len() == 3 && code.chars().all(|c| c.is_ascii_uppercase()) => {
                fields.iso_currency_code = Some(code.clone())
            }
            Some(_) => return Err("iso_currency_code must be three capital letters, such as USD.".into()),
        }
        match arguments.get("roll_over") {
            None => {}
            Some(Value::Bool(roll_over)) => fields.roll_over = Some(*roll_over),
            Some(_) => return Err("roll_over must be true or false.".into()),
        }
        match arguments.get("roll_over_start_date") {
            None => {}
            Some(Value::Null) => fields.roll_over_start_date = Some(None),
            Some(Value::String(text)) if text.len() == 10 => {
                let day = parse_day(text).ok_or("roll_over_start_date must be a date as YYYY-MM-DD.")?;
                fields.roll_over_start_date = Some(Some(day));
            }
            Some(_) => return Err("roll_over_start_date must be a date as YYYY-MM-DD, or null.".into()),
        }
        match arguments.get("capacities") {
            None => {}
            Some(Value::Array(list)) => {
                if list.len() > MAX_CAPACITIES {
                    return Err(format!("capacities can hold at most {MAX_CAPACITIES}."));
                }
                let capacities = list.iter().map(|value| CapacityInput::parse(value, kind)).collect::<Result<Vec<_>, _>>()?;
                let mut days: Vec<Option<NaiveDate>> = capacities.iter().map(|capacity| capacity.active_from).collect();
                days.sort();
                if days.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err("Two capacities start on the same day: give each its own active_from.".into());
                }
                fields.capacities = Some(capacities);
            }
            Some(_) => return Err("capacities must be an array.".into()),
        }
        Ok(fields)
    }

    fn is_empty(&self) -> bool {
        self == &Fields::default()
    }

    /// The fields set, in the arguments' order.
    fn names(&self) -> Vec<&'static str> {
        let set = [
            self.name.is_some(),
            self.iso_currency_code.is_some(),
            self.roll_over.is_some(),
            self.roll_over_start_date.is_some(),
            self.capacities.is_some(),
        ];
        Self::ARGUMENTS.iter().zip(set).filter(|(_, set)| *set).map(|(name, _)| *name).collect()
    }

    /// The columns to write, as the app's routes take them. A capacity keeps
    /// the id of the one in `existing` that starts on the same day, so the
    /// app sees it as the same capacity changed.
    fn data(&self, existing: &[Json]) -> Obj {
        let mut data = Obj::new();
        if let Some(name) = &self.name {
            data.insert("name".into(), json!(name));
        }
        if let Some(code) = &self.iso_currency_code {
            data.insert("iso_currency_code".into(), json!(code));
        }
        if let Some(roll_over) = self.roll_over {
            data.insert("roll_over".into(), json!(roll_over));
        }
        if let Some(day) = &self.roll_over_start_date {
            data.insert("roll_over_start_date".into(), json!(day.map(|day| day.to_string())));
        }
        if let Some(capacities) = &self.capacities {
            // The day an existing capacity starts on: `Some(None)` for none, `None` when it holds one this can't read.
            let start_of = |capacity: &Json| match capacity.get("active_from") {
                None | Some(Json::Null) => Some(None),
                Some(active_from) => active_from.as_str().and_then(parse_day).map(Some),
            };
            let id_of = |day: Option<NaiveDate>| {
                existing
                    .iter()
                    .find(|capacity| start_of(capacity) == Some(day))
                    .and_then(|capacity| capacity.get("capacity_id").and_then(Json::as_str))
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
            };
            let mut sorted = capacities.clone();
            sorted.sort_by_key(|capacity| capacity.active_from);
            let stored: Vec<Json> = sorted
                .iter()
                .map(|capacity| {
                    let mut stored = Obj::new();
                    stored.insert("capacity_id".into(), json!(id_of(capacity.active_from)));
                    stored.insert("month".into(), num(capacity.month));
                    if let Some(day) = capacity.active_from {
                        stored.insert("active_from".into(), json!(format!("{day}T00:00:00")));
                    }
                    stored.insert("is_synced".into(), json!(capacity.synced));
                    stored
                })
                .map(Json::Object)
                .collect();
            data.insert("capacities".into(), Json::Array(stored));
        }
        data
    }

    /// What the tool answers it set.
    fn answer(&self, kind: Kind, id: &str) -> Value {
        let mut answer = Map::new();
        answer.insert(kind.id_key().into(), json!(id));
        if let Some(name) = &self.name {
            answer.insert("name".into(), json!(name));
        }
        if let Some(code) = &self.iso_currency_code {
            answer.insert("iso_currency_code".into(), json!(code));
        }
        if let Some(roll_over) = self.roll_over {
            answer.insert("roll_over".into(), json!(roll_over));
        }
        if let Some(day) = &self.roll_over_start_date {
            answer.insert("roll_over_start_date".into(), json!(day.map(|day| day.to_string())));
        }
        if let Some(capacities) = &self.capacities {
            let mut sorted = capacities.clone();
            sorted.sort_by_key(|capacity| capacity.active_from);
            answer.insert("capacities".into(), Value::Array(sorted.iter().map(CapacityInput::answer).collect()));
        }
        Value::Object(answer)
    }
}

fn refuse_unknown(arguments: &Map<String, Value>, own: &[&str], tool: &str) -> Result<(), String> {
    match arguments.keys().find(|key| !own.contains(&key.as_str()) && !Fields::ARGUMENTS.contains(&key.as_str())) {
        Some(unknown) => Err(format!(
            "Unknown argument: {unknown}. {tool} takes {}, name, iso_currency_code, roll_over, roll_over_start_date and capacities.",
            own.join(", ")
        )),
        None => Ok(()),
    }
}

fn id_argument(arguments: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.trim().is_empty() => Ok(Some(id.trim().to_string())),
        Some(_) => Err(format!("{key} must be an id from list_budgets.")),
    }
}

/// `create_budget_item`'s arguments, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemCreation {
    kind: Kind,
    parent_id: Option<String>,
    fields: Fields,
}

impl ItemCreation {
    pub fn parse(arguments: &Map<String, Value>) -> Result<ItemCreation, String> {
        refuse_unknown(arguments, &["kind", "parent_id"], "create_budget_item")?;
        let kind = Kind::parse(arguments)?;
        let parent_id = id_argument(arguments, "parent_id")?;
        match (kind.parent(), &parent_id) {
            (Some(parent), None) => return Err(format!("A {} needs parent_id: the {} it goes in.", kind.label(), parent.id_key())),
            (None, Some(_)) => return Err("A budget goes in nothing: leave parent_id out.".into()),
            _ => {}
        }
        let fields = Fields::parse(arguments, kind)?;
        if fields.name.is_none() {
            return Err("name is required.".into());
        }
        Ok(ItemCreation { kind, parent_id, fields })
    }
}

/// `update_budget_item`'s arguments, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemChange {
    kind: Kind,
    id: String,
    fields: Fields,
}

impl ItemChange {
    pub fn parse(arguments: &Map<String, Value>) -> Result<ItemChange, String> {
        refuse_unknown(arguments, &["kind", "id"], "update_budget_item")?;
        let kind = Kind::parse(arguments)?;
        let Some(id) = id_argument(arguments, "id")? else { return Err("id is required.".into()) };
        let fields = Fields::parse(arguments, kind)?;
        if fields.is_empty() {
            return Err("Nothing to change: give name, iso_currency_code, roll_over, roll_over_start_date or capacities.".into());
        }
        Ok(ItemChange { kind, id, fields })
    }
}

/// Whether `id` can name an item: the ids are uuids, and the database
/// refuses to compare anything else with one.
pub(super) fn is_id(id: &str) -> bool {
    hoie_database_client::Uuid::parse(id.trim()).is_some()
}

/// One of the user's live items of `kind`, as list_budgets would list it.
async fn find(user: &MaskedUser, kind: Kind, id: &str) -> anyhow::Result<Option<Json>> {
    if !is_id(id) {
        return Ok(None);
    }
    let (table, to_json): (_, fn(&_) -> Json) = match kind {
        Kind::Budget => (&budget::TABLE, budget::to_json),
        Kind::Section => (&section::TABLE, section::to_json),
        Kind::Category => (&category::TABLE, category::to_json),
    };
    let row = table.query_one(filters! { kind.id_key() => json!(id), "user_id" => shared_with(user) }).await?;
    Ok(row.as_ref().map(to_json))
}

/// Tells the open tabs, logs the change and gives the answer.
fn changed(user: &MaskedUser, kind: Kind, id: &str, fields: &Fields, message: &str) -> Value {
    spawn_emit_to_sharing_group(&user.user_id, kind.domain(), None);
    logger::info(
        message,
        Some(&crate::ctx! { "userId": user.user_id, "kind": kind.label(), "id": id, "fields": fields.names().join(",") }),
    );
    fields.answer(kind, id)
}

pub async fn create_item(user: &MaskedUser, creation: &ItemCreation) -> ToolResult {
    let kind = creation.kind;
    let mut data = creation.fields.data(&[]);
    if let (Some(parent), Some(parent_id)) = (kind.parent(), &creation.parent_id) {
        if !is_id(parent_id) {
            return Ok(Err(parent.not_found()));
        }
        // The repository adds it only to a live parent the user or their sharing group own.
        data.insert(parent.id_key().into(), json!(parent_id));
    }
    let created = match kind {
        Kind::Budget => create_budget(user, &data).await?,
        Kind::Section => create_section(user, &data).await?,
        Kind::Category => create_category(user, &data).await?,
    };
    let Some(created) = created else {
        // The repository answers nothing when the parent is not the user's to add to.
        match kind.parent() {
            Some(parent) => return Ok(Err(parent.not_found())),
            None => anyhow::bail!("The new budget was not stored."),
        }
    };
    let Some(id) = created.get(kind.id_key()).and_then(Json::as_str) else {
        anyhow::bail!("The new {} has no id.", kind.label());
    };
    let mut answer = changed(user, kind, id, &creation.fields, "Connector created a budget item");
    if let (Some(parent), Some(parent_id), Value::Object(answer)) = (kind.parent(), &creation.parent_id, &mut answer) {
        answer.insert(parent.id_key().into(), json!(parent_id));
    }
    Ok(Ok(answer))
}

pub async fn update_item(user: &MaskedUser, change: &ItemChange) -> ToolResult {
    let kind = change.kind;
    let Some(item) = find(user, kind, &change.id).await? else { return Ok(Err(kind.not_found())) };
    let existing = item.get("capacities").and_then(Json::as_array).cloned().unwrap_or_default();
    let data = change.fields.data(&existing);
    let updated = match kind {
        Kind::Budget => update_budget(user, &change.id, &data).await?,
        Kind::Section => update_section(user, &change.id, &data).await?,
        Kind::Category => update_category(user, &change.id, &data).await?,
    };
    if !updated {
        return Ok(Err(kind.not_found()));
    }
    Ok(Ok(changed(user, kind, &change.id, &change.fields, "Connector changed a budget item")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn a_creation_needs_a_kind_a_name_and_the_parent_its_kind_goes_in() {
        let refused = |value: Value| ItemCreation::parse(&args(value)).unwrap_err();
        assert_eq!(refused(json!({ "name": "Home" })), "kind must be budget, section or category.");
        assert_eq!(refused(json!({ "kind": "budget" })), "name is required.");
        assert_eq!(refused(json!({ "kind": "budget", "name": "  " })), "name must not be empty.");
        assert_eq!(refused(json!({ "kind": "section", "name": "Food" })), "A section needs parent_id: the budget_id it goes in.");
        assert_eq!(refused(json!({ "kind": "category", "name": "Food" })), "A category needs parent_id: the section_id it goes in.");
        assert_eq!(refused(json!({ "kind": "budget", "name": "Home", "parent_id": "b" })), "A budget goes in nothing: leave parent_id out.");
        assert_eq!(
            refused(json!({ "kind": "section", "name": "Food", "parent_id": "b", "iso_currency_code": "USD" })),
            "Only a budget has an iso_currency_code."
        );
        assert_eq!(
            refused(json!({ "kind": "budget", "name": "Home", "amount": 3 })),
            "Unknown argument: amount. create_budget_item takes kind, parent_id, name, iso_currency_code, roll_over, roll_over_start_date and capacities."
        );
        let created = ItemCreation::parse(&args(json!({ "kind": "category", "name": " Groceries ", "parent_id": "s-1" }))).unwrap();
        assert_eq!(
            created,
            ItemCreation {
                kind: Kind::Category,
                parent_id: Some("s-1".into()),
                fields: Fields { name: Some("Groceries".into()), ..Fields::default() }
            }
        );
    }

    #[test]
    fn a_change_needs_an_id_and_something_to_change() {
        let refused = |value: Value| ItemChange::parse(&args(value)).unwrap_err();
        assert_eq!(ItemChange::parse(&args(json!({ "kind": "budget", "id": " b-1 ", "name": "x" }))).unwrap().id, "b-1");
        assert_eq!(refused(json!({ "kind": "budget", "id": "  ", "name": "x" })), "id must be an id from list_budgets.");
        assert_eq!(refused(json!({ "kind": "budget", "name": "Home" })), "id is required.");
        assert_eq!(
            refused(json!({ "kind": "budget", "id": "b-1" })),
            "Nothing to change: give name, iso_currency_code, roll_over, roll_over_start_date or capacities."
        );
        assert_eq!(refused(json!({ "kind": "budget", "id": "b-1", "iso_currency_code": "usd" })), "iso_currency_code must be three capital letters, such as USD.");
        assert_eq!(refused(json!({ "kind": "budget", "id": "b-1", "roll_over": "yes" })), "roll_over must be true or false.");
        assert_eq!(
            refused(json!({ "kind": "budget", "id": "b-1", "roll_over_start_date": "2026-1-5" })),
            "roll_over_start_date must be a date as YYYY-MM-DD, or null."
        );
        assert_eq!(
            refused(json!({ "kind": "budget", "id": "b-1", "parent_id": "x" })),
            "Unknown argument: parent_id. update_budget_item takes kind, id, name, iso_currency_code, roll_over, roll_over_start_date and capacities."
        );
        let change = ItemChange::parse(&args(json!({ "kind": "section", "id": "s-1", "roll_over": true, "roll_over_start_date": "2026-01-01" }))).unwrap();
        assert_eq!(change.fields.names(), ["roll_over", "roll_over_start_date"]);
        assert_eq!(
            Value::Object(change.fields.data(&[])),
            json!({ "roll_over": true, "roll_over_start_date": "2026-01-01" })
        );
        let cleared = ItemChange::parse(&args(json!({ "kind": "section", "id": "s-1", "roll_over_start_date": null }))).unwrap();
        assert_eq!(Value::Object(cleared.fields.data(&[])), json!({ "roll_over_start_date": null }));
    }

    #[test]
    fn capacities_are_checked_one_by_one_and_against_each_other() {
        let refused = |kind: &str, capacities: Value| {
            ItemChange::parse(&args(json!({ "kind": kind, "id": "x", "capacities": capacities }))).unwrap_err()
        };
        assert_eq!(refused("budget", json!({})), "capacities must be an array.");
        assert_eq!(refused("budget", json!([3])), "Each capacity must be an object.");
        assert_eq!(refused("budget", json!([{}])), "A capacity needs month, unless it is synced.");
        assert_eq!(
            refused("budget", json!([{ "month": 1, "capacity_id": "c" }])),
            "Unknown capacity field: capacity_id. A capacity takes month, active_from and synced."
        );
        assert_eq!(
            refused("budget", json!([{ "month": 4e38 }])),
            "A capacity's month must be a number from -3.402823567e38 to 3.402823567e38."
        );
        assert_eq!(refused("budget", json!([{ "month": "5" }])), "A capacity's month must be a number from -3.402823567e38 to 3.402823567e38.");
        assert_eq!(refused("budget", json!([{ "month": 1, "active_from": "2026-02-30" }])), "A capacity's active_from must be a date as YYYY-MM-DD.");
        assert_eq!(refused("category", json!([{ "month": 1, "synced": true }])), "Only a budget's or a section's capacity can be synced.");
        assert_eq!(
            refused("budget", json!([{ "month": 1 }, { "month": 2, "active_from": null }])),
            "Two capacities start on the same day: give each its own active_from."
        );
        assert_eq!(
            refused("budget", json!([{ "month": 1, "active_from": "2026-01-01" }, { "month": 2, "active_from": "2026-01-01T00:00:00" }])),
            "Two capacities start on the same day: give each its own active_from."
        );
        let many: Vec<Value> = (0..=MAX_CAPACITIES).map(|_| json!({ "month": 1 })).collect();
        assert_eq!(refused("budget", Value::Array(many)), "capacities can hold at most 100.");

        let change = ItemChange::parse(&args(json!({
            "kind": "section",
            "id": "x",
            "capacities": [{ "month": 700, "active_from": "2026-02-01" }, { "synced": true }, { "month": NO_LIMIT, "active_from": "2027-01-01T00:00:00" }],
        })))
        .unwrap();
        assert_eq!(
            change.fields.capacities.unwrap(),
            [
                CapacityInput { month: 700.0, active_from: Some(day("2026-02-01")), synced: false },
                CapacityInput { month: 0.0, active_from: None, synced: true },
                CapacityInput { month: NO_LIMIT, active_from: Some(day("2027-01-01")), synced: false },
            ]
        );
    }

    #[test]
    fn only_a_uuid_can_name_an_item() {
        assert!(is_id("6f1c2a3b-4d5e-4f60-8a9b-0c1d2e3f4a5b"));
        for id in ["no-such-budget", "", "6f1c2a3b", "{6f1c2a3b-4d5e-4f60-8a9b-0c1d2e3f4a5b}"] {
            assert!(!is_id(id), "{id}");
        }
    }

    #[test]
    fn capacities_are_stored_in_order_as_the_app_stores_them_keeping_the_ids_of_the_same_days() {
        let change = ItemChange::parse(&args(json!({
            "kind": "category",
            "id": "x",
            "capacities": [{ "month": 700, "active_from": "2026-02-01" }, { "month": 600 }],
        })))
        .unwrap();
        let existing = [
            // A start this can't read is no match for the capacity with none.
            json!({ "capacity_id": "c0", "month": 400, "active_from": "2026-01-01T00:00:00.000Z" }),
            json!({ "capacity_id": "c1", "month": 500 }),
            json!({ "capacity_id": "c2", "month": 650, "active_from": "2026-03-01T00:00:00" }),
        ];
        let data = change.fields.data(&existing);
        let capacities = data["capacities"].as_array().unwrap();
        assert_eq!(capacities[0], json!({ "capacity_id": "c1", "month": 600, "is_synced": false }));
        assert_eq!(capacities[1]["month"], json!(700));
        assert_eq!(capacities[1]["active_from"], json!("2026-02-01T00:00:00"));
        assert_eq!(capacities[1]["is_synced"], json!(false));
        let new_id = capacities[1]["capacity_id"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(new_id).is_ok(), "{new_id}");
        assert_eq!(
            change.fields.answer(Kind::Category, "x"),
            json!({
                "category_id": "x",
                "capacities": [
                    { "month": 600, "active_from": null, "synced": false },
                    { "month": 700, "active_from": "2026-02-01", "synced": false },
                ],
            })
        );
    }
}
