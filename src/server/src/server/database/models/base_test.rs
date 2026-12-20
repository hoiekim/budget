//! The generic `Table` statements against a real database (see
//! `client::test_database`; skipped, passing, without `TEST_DATABASE_URL`).
//! Every test writes rows of its own ids, so they can share the database.

use serde_json::json;

use super::base::{Check, Column, Constraint, Table, UpdateArgs};
use super::js_object::testing::obj;
use super::{budget, sharing, transaction, user};
use crate::filters;
use crate::js::{Json, Obj};
use crate::server::database::client::{pool, test_database, with_transaction, Executor};
use crate::server::database::database::{
    shared_with, AdditionalWhere, DateRange, Filter, SearchFilters,
};
use crate::server::database::models::MaskedUser;
use crate::server::database::schema::table_def;
use hoie_database_client::{Db, Insert};

static WIDGETS: Table = Table {
    name: "widgets",
    primary_key: "widget_id",
    schema: &[
        Column::varchar("widget_id", 255).primary_key(),
        Column::varchar("user_id", 255),
        Column::varchar("label", 255),
        Column::varchar("note", 255),
        Column::timestamp("updated").default_now(),
        Column::boolean("is_deleted").default_bool(false),
    ],
    constraints: &[Constraint::Unique {
        name: "widgets_owner_label_unique",
        columns: &["user_id", "label"],
    }],
    indexes: &[],
    model: "WidgetModel",
    checks: &[
        ("widget_id", Check::String),
        ("user_id", Check::NullableString),
        ("label", Check::NullableString),
        ("note", Check::NullableString),
        ("updated", Check::NullableString),
        ("is_deleted", Check::NullableBoolean),
    ],
    supports_soft_delete: true,
};

/// The test database, with the widgets table.
async fn ready() -> bool {
    if !test_database::ready().await {
        return false;
    }
    pool()
        .raw()
        .unwrap()
        .create_table_if_not_exists(table_def(&WIDGETS))
        .await
        .unwrap();
    true
}

fn id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

async fn widget(widget_id: &str) -> Obj {
    let rows = WIDGETS
        .query(
            filters! { "widget_id" => widget_id },
            SearchFilters {
                exclude_deleted: Some(false),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    rows.into_iter()
        .next()
        .unwrap_or_else(|| panic!("no widget {widget_id}"))
}

async fn put(data: Json) {
    WIDGETS
        .insert(&obj(data), None, false)
        .await
        .unwrap()
        .expect("inserted");
}

// "Table.upsert conflict clause"

#[test]
fn with_no_allowlist_every_supplied_column_is_rewritten_including_the_owner() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w, u1, u2) = (id("w"), id("u"), id("u"));
        put(json!({ "widget_id": w, "user_id": u1, "label": "a" })).await;
        let row = WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "user_id": u2, "label": "b" })),
                None,
                None,
                None,
            )
            .await
            .unwrap()
            .unwrap();
        // The whole row comes back, columns in declaration order.
        assert_eq!(
            row.keys().collect::<Vec<_>>(),
            [
                "widget_id",
                "user_id",
                "label",
                "note",
                "updated",
                "is_deleted"
            ]
        );
        assert_eq!(
            (row["user_id"].clone(), row["label"].clone()),
            (json!(u2), json!("b"))
        );
    })
}

#[test]
fn an_allowlist_narrows_the_rewrite_to_exactly_its_members() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w, u1, u2) = (id("w"), id("u"), id("u"));
        put(json!({ "widget_id": w, "user_id": u1, "label": "a" })).await;
        WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "user_id": u2, "label": "b" })),
                Some(&["label"]),
                None,
                None,
            )
            .await
            .unwrap();
        let row = widget(&w).await;
        assert_eq!(
            (row["user_id"].clone(), row["label"].clone()),
            (json!(u1), json!("b"))
        );
    })
}

#[test]
fn an_empty_allowlist_means_do_nothing_not_do_update() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w, u1, u2) = (id("w"), id("u"), id("u"));
        put(json!({ "widget_id": w, "user_id": u1, "label": "a" })).await;
        let answer = WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "user_id": u2 })),
                Some(&[]),
                None,
                None,
            )
            .await
            .unwrap();
        assert!(answer.is_none());
        assert_eq!(widget(&w).await["user_id"], json!(u1));
    })
}

#[test]
fn an_undefined_value_is_left_alone_and_an_explicit_null_overwrites() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let w = id("w");
        put(json!({ "widget_id": w, "label": "a", "note": "keep" })).await;
        // `note` is undefined here: the key is absent.
        WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "label": "b" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(widget(&w).await["note"], json!("keep"));
        WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "label": "c" })),
                Some(&["label", "note"]),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(widget(&w).await["note"], json!("keep"));
        WIDGETS
            .upsert(
                &obj(json!({ "widget_id": w, "label": "d", "note": null })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(widget(&w).await["note"], Json::Null);
    })
}

#[test]
fn other_conflict_columns_find_the_row_and_are_never_rewritten() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w, owner) = (id("w"), id("u"));
        put(json!({ "widget_id": w, "user_id": owner, "label": "l", "note": "n1" })).await;
        let data =
            obj(json!({ "widget_id": id("other"), "user_id": owner, "label": "l", "note": "n2" }));
        let row = WIDGETS
            .upsert(
                &data,
                Some(&["user_id", "label", "note"]),
                None,
                Some(&["user_id", "label"]),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row["widget_id"].clone(), row["note"].clone()),
            (json!(w), json!("n2"))
        );
        assert!(
            WIDGETS
                .upsert(&data, None, None, Some(&["note"]))
                .await
                .is_err(),
            "no unique index on (note)"
        );
    })
}

// "Table.upsertMany"

#[test]
fn a_repeated_primary_key_collapses_to_one_row_last_write_winning() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let w = id("w");
        let rows = [
            obj(json!({ "widget_id": w, "label": "first" })),
            obj(json!({ "widget_id": w, "label": "second" })),
        ];
        let upserted = WIDGETS.upsert_many(&rows, None, None).await.unwrap();
        assert_eq!(upserted.len(), 1);
        assert_eq!(widget(&w).await["label"], json!("second"));
    })
}

#[test]
fn rows_are_grouped_by_defined_column_set_so_an_absent_column_keeps_its_value() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w1, w2) = (id("w"), id("w"));
        put(json!({ "widget_id": w2, "label": "old", "note": "stored" })).await;
        let rows = [
            obj(json!({ "widget_id": w1, "label": "a", "note": "keep" })),
            obj(json!({ "widget_id": w2, "label": "b" })),
        ];
        assert_eq!(
            WIDGETS.upsert_many(&rows, None, None).await.unwrap().len(),
            2
        );
        assert_eq!(widget(&w1).await["note"], json!("keep"));
        let second = widget(&w2).await;
        assert_eq!(
            (second["label"].clone(), second["note"].clone()),
            (json!("b"), json!("stored"))
        );
    })
}

// Searches, updates and deletes

#[test]
fn a_search_matches_null_not_null_lists_ranges_and_live_rows_in_order() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let owner = id("u");
        for (n, note) in [
            (1, json!("x")),
            (2, Json::Null),
            (3, json!("y")),
            (4, json!("z")),
        ] {
            put(json!({ "widget_id": format!("{owner}-{n}"), "user_id": owner, "label": format!("L{n}"), "note": note })).await;
        }
        WIDGETS
            .soft_delete(&json!(format!("{owner}-4")), None)
            .await
            .unwrap();
        let ids = |rows: Vec<Obj>| {
            rows.iter()
                .map(|row| {
                    row["widget_id"]
                        .as_str()
                        .unwrap()
                        .rsplit('-')
                        .next()
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>()
        };
        let search = |filters, options| WIDGETS.query(filters, options, None);
        let mine = || SearchFilters {
            user_id: Some(Filter::from(owner.as_str())),
            order_by: Some("widget_id".into()),
            ..Default::default()
        };

        assert_eq!(
            ids(search(filters! {}, mine()).await.unwrap()),
            ["1", "2", "3"]
        );
        assert_eq!(
            ids(search(filters! { "note" => Json::Null }, mine())
                .await
                .unwrap()),
            ["2"]
        );
        assert_eq!(
            ids(search(filters! { "note" => Filter::IsNotNull }, mine())
                .await
                .unwrap()),
            ["1", "3"]
        );
        let listed = SearchFilters {
            in_filters: vec![("label".into(), vec![json!("L1"), json!("L3"), json!("L4")])],
            ..mine()
        };
        assert_eq!(ids(search(filters! {}, listed).await.unwrap()), ["1", "3"]);
        let with_deleted = SearchFilters {
            exclude_deleted: Some(false),
            order_by: Some("widget_id DESC".into()),
            ..mine()
        };
        assert_eq!(
            ids(search(filters! {}, with_deleted).await.unwrap()),
            ["4", "3", "2", "1"]
        );
        let ranged = SearchFilters {
            date_range: Some(DateRange {
                column: "label".into(),
                start: Some("L2".into()),
                end: Some("".into()),
            }),
            ..mine()
        };
        assert_eq!(ids(search(filters! {}, ranged).await.unwrap()), ["2", "3"]);
        let page = SearchFilters {
            after: Some(("widget_id".into(), json!(format!("{owner}-1")))),
            limit: Some(1),
            ..mine()
        };
        assert_eq!(ids(search(filters! {}, page).await.unwrap()), ["2"]);
        let anyone = SearchFilters {
            user_id: Some(Filter::from("")),
            equals_ignoring_case: Some(("label".into(), "l3".into())),
            ..mine()
        };
        assert!(ids(search(filters! { "user_id" => owner.as_str() }, anyone)
            .await
            .unwrap())
        .contains(&"3".to_string()));
        assert!(search(
            filters! {},
            SearchFilters {
                order_by: Some("lower(label)".into()),
                ..mine()
            }
        )
        .await
        .is_err());
    })
}

#[test]
fn a_value_as_given_is_compared_as_it_is_and_not_as_the_column_type() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let owner = id("u");
        put(json!({ "widget_id": id("w"), "user_id": owner, "label": "5" })).await;
        let search = |label: Filter| {
            WIDGETS.query(
                filters! { "user_id" => owner.as_str(), "label" => label },
                SearchFilters::default(),
                None,
            )
        };
        assert_eq!(search(Filter::from(5)).await.unwrap().len(), 1);
        assert_eq!(search(Filter::AsGiven(json!("5"))).await.unwrap().len(), 1);
        assert!(search(Filter::AsGiven(json!(5))).await.is_err());
        assert!(search(Filter::AsGiven(json!(true))).await.is_err());
        assert_eq!(search(Filter::AsGiven(json!({}))).await.unwrap().len(), 0);
    })
}

#[test]
fn an_update_sets_updated_skips_raw_and_leaves_soft_deleted_rows_alone() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (w, owner) = (id("w"), id("u"));
        put(json!({ "widget_id": w, "user_id": owner, "label": "a" })).await;
        let before = widget(&w).await["updated"].clone();
        // `updated` reads back in whole milliseconds.
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let data = obj(json!({ "label": "b" }));
        let wrong_owner = UpdateArgs {
            user_id: Some(Filter::from("someone")),
            ..Default::default()
        };
        assert!(WIDGETS
            .update(&json!(w), &data, wrong_owner)
            .await
            .unwrap()
            .is_none());
        let returning = ["widget_id", "label"];
        let args = UpdateArgs {
            user_id: Some(Filter::from(owner.as_str())),
            returning: Some(&returning),
            ..Default::default()
        };
        let row = WIDGETS
            .update(&json!(w), &data, args)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Json::Object(row), json!({ "widget_id": w, "label": "b" }));
        assert_ne!(widget(&w).await["updated"], before);
        let only_raw = obj(json!({ "raw": {} }));
        assert!(WIDGETS
            .update(&json!(w), &only_raw, UpdateArgs::default())
            .await
            .unwrap()
            .is_none());
        let unnoted = [AdditionalWhere::new("note", Json::Null)];
        let args = UpdateArgs {
            extra_where: &unnoted,
            ..Default::default()
        };
        assert!(WIDGETS
            .update(&json!(w), &obj(json!({ "note": "n" })), args)
            .await
            .unwrap()
            .is_some());

        assert!(WIDGETS
            .soft_delete(&json!(w), Some(Filter::from(owner.as_str())))
            .await
            .unwrap());
        assert!(WIDGETS
            .update(
                &json!(w),
                &obj(json!({ "label": "c" })),
                UpdateArgs::default()
            )
            .await
            .unwrap()
            .is_none());
        let revive = UpdateArgs {
            exclude_deleted: Some(false),
            ..Default::default()
        };
        assert!(WIDGETS
            .update(&json!(w), &obj(json!({ "is_deleted": false })), revive)
            .await
            .unwrap()
            .is_some());
    })
}

#[test]
fn bulk_and_hard_deletes_count_the_rows_they_touch() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let owner = id("u");
        let ids: Vec<String> = (1..=5).map(|n| format!("{owner}-{n}")).collect();
        for (n, w) in ids.iter().enumerate() {
            put(json!({ "widget_id": w, "user_id": owner, "label": format!("L{n}"), "note": if n < 2 { "a" } else { "b" } })).await;
        }
        let first_two = [json!(ids[0]), json!(ids[1]), json!(ids[1])];
        assert_eq!(
            WIDGETS
                .query_by_ids(&first_two, &[("user_id", Filter::from(owner.as_str()))])
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            WIDGETS
                .query_by_ids(&first_two, &[("user_id", Filter::Value(Json::Null))])
                .await
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            WIDGETS
                .bulk_soft_delete(
                    &first_two,
                    &[("user_id", Filter::from(owner.as_str()))],
                    None
                )
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            WIDGETS.query_by_ids(&first_two, &[]).await.unwrap().len(),
            0
        );
        assert_eq!(
            WIDGETS
                .bulk_soft_delete_by_column("note", &json!([]), None, None)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            WIDGETS
                .bulk_soft_delete_by_column(
                    "label",
                    &json!(["L2", "L3"]),
                    Some(Filter::from(owner.as_str())),
                    None
                )
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            WIDGETS
                .hard_delete_by_column("user_id", &json!(owner))
                .await
                .unwrap(),
            5
        );
        assert!(!WIDGETS.hard_delete(&json!(ids[4])).await.unwrap());
        put(json!({ "widget_id": ids[0], "user_id": owner, "label": "x" })).await;
        put(json!({ "widget_id": ids[1], "user_id": owner, "label": "y" })).await;
        assert_eq!(
            WIDGETS
                .bulk_hard_delete(&[json!(ids[0]), json!(ids[4])], Vec::new())
                .await
                .unwrap(),
            1
        );
        assert!(WIDGETS
            .delete_by_condition("label", "LIKE", &json!("x"), Vec::new())
            .await
            .is_err());
        assert_eq!(
            WIDGETS
                .delete_by_condition("user_id", "=", &json!(owner), Vec::new())
                .await
                .unwrap(),
            1
        );
    })
}

#[test]
fn a_count_and_a_narrowed_delete_match_only_the_filtered_rows() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let owner = id("u");
        let ids: Vec<String> = (0..4).map(|_| id("w")).collect();
        put(json!({ "widget_id": ids[0], "user_id": owner, "label": "a" })).await;
        put(json!({ "widget_id": ids[1], "user_id": owner, "label": "b", "note": "kept" })).await;
        put(json!({ "widget_id": ids[2], "user_id": owner, "label": "c" })).await;
        put(json!({ "widget_id": ids[3], "user_id": owner, "label": "d", "is_deleted": true })).await;
        // A null filter is `IS NULL`; a soft-deleted row is not counted.
        assert_eq!(WIDGETS.count(filters! { "user_id" => owner.as_str() }).await.unwrap(), 3);
        assert_eq!(
            WIDGETS.count(filters! { "user_id" => owner.as_str(), "note" => Json::Null }).await.unwrap(),
            2
        );
        // The comparison and every filter must hold.
        assert_eq!(
            WIDGETS
                .delete_by_condition("label", "<=", &json!("b"), filters! { "user_id" => owner.as_str(), "note" => Json::Null })
                .await
                .unwrap(),
            1
        );
        assert_eq!(WIDGETS.count(filters! { "user_id" => owner.as_str() }).await.unwrap(), 2);
        assert_eq!(widget(&ids[1]).await["note"], json!("kept"));
        // Of the ids given, only the rows the filters match go.
        assert_eq!(
            WIDGETS
                .bulk_hard_delete(&[json!(ids[1]), json!(ids[2])], filters! { "note" => Json::Null })
                .await
                .unwrap(),
            1
        );
        assert_eq!(widget(&ids[1]).await["note"], json!("kept"));
    })
}

#[test]
fn a_composite_key_table_refuses_the_single_key_helpers() {
    test_database::run(async {
        let error = super::rejected_category::TABLE
            .insert(&obj(json!({ "transaction_id": "t" })), None, false)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Table.insert() is not supported on 'rejected_categories' — composite PRIMARY KEY tables must write through the executor in their repository layer."
        );
    })
}

// Sharing groups

async fn new_user(name: &str) -> MaskedUser {
    let username = format!("{name}-{}", uuid::Uuid::new_v4().simple());
    let row = user::TABLE
        .insert(
            &obj(json!({ "username": username })),
            Some(&["user_id", "username"]),
            false,
        )
        .await
        .unwrap()
        .unwrap();
    MaskedUser {
        user_id: row["user_id"].as_str().unwrap().to_string(),
        username,
    }
}

async fn new_budget(owner: &MaskedUser) -> String {
    let row = budget::TABLE
        .insert(
            &obj(json!({ "user_id": owner.user_id, "name": "B" })),
            None,
            false,
        )
        .await
        .unwrap()
        .unwrap();
    row["budget_id"].as_str().unwrap().to_string()
}

#[test]
fn shared_with_reaches_the_whole_group_and_nobody_else() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (ann, bob, cy) = (
            new_user("ann").await,
            new_user("bob").await,
            new_user("cy").await,
        );
        let group = uuid::Uuid::new_v4().to_string();
        for member in [&ann, &bob] {
            sharing::MEMBERS_TABLE
                .insert(
                    &obj(json!({ "user_id": member.user_id, "group_id": group })),
                    None,
                    false,
                )
                .await
                .unwrap();
        }
        let (a, b, c) = (
            new_budget(&ann).await,
            new_budget(&bob).await,
            new_budget(&cy).await,
        );

        let mut seen: Vec<String> = budget::TABLE
            .query(
                filters! { "user_id" => shared_with(&ann) },
                SearchFilters::default(),
                None,
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row["budget_id"].as_str().unwrap().to_string())
            .collect();
        seen.sort();
        let mut expected = vec![a.clone(), b.clone()];
        expected.sort();
        assert_eq!(seen, expected);
        let cys = budget::TABLE
            .query(
                filters! {},
                SearchFilters {
                    user_id: Some(shared_with(&cy)),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(cys.len(), 1);

        let rename = obj(json!({ "name": "renamed" }));
        let as_ann = || UpdateArgs {
            user_id: Some(shared_with(&ann)),
            ..Default::default()
        };
        assert!(budget::TABLE
            .update(&json!(b), &rename, as_ann())
            .await
            .unwrap()
            .is_some());
        assert!(budget::TABLE
            .update(&json!(c), &rename, as_ann())
            .await
            .unwrap()
            .is_none());
        assert!(!budget::TABLE
            .soft_delete(&json!(c), Some(shared_with(&ann)))
            .await
            .unwrap());
        assert_eq!(
            budget::TABLE
                .bulk_soft_delete(
                    &[json!(b), json!(c)],
                    &[("user_id", shared_with(&ann))],
                    None
                )
                .await
                .unwrap(),
            1
        );
        assert!(budget::TABLE
            .query(
                filters! {},
                SearchFilters {
                    user_id: Some(Filter::SharedWith("nope".into())),
                    ..Default::default()
                },
                None
            )
            .await
            .is_err());
    })
}

// Values and transactions

#[test]
fn values_come_back_as_the_old_client_gave_them() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let owner = new_user("val").await;
        let t = id("t");
        let data = obj(json!({
            "transaction_id": t, "user_id": owner.user_id, "account_id": "acc", "amount": 12.345,
            "date": "2024-01-15", "raw": { "b": 1.0, "10": [1, 2.5], "2": null }, "label_category_confidence": 0.25,
        }));
        transaction::TABLE.insert(&data, None, false).await.unwrap();
        let row = transaction::TABLE
            .query(
                filters! { "transaction_id" => t.as_str() },
                SearchFilters::default(),
                None,
            )
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row["amount"], json!(12.35));
        assert_eq!(row["date"], json!("2024-01-15"));
        assert_eq!(row["pending"], json!(false));
        assert_eq!(row["source"], json!("plaid"));
        assert_eq!(row["label_category_confidence"], json!(0.25));
        assert_eq!(
            serde_json::to_string(&row["raw"]).unwrap(),
            r#"{"2":null,"10":[1,2.5],"b":1}"#
        );
        let updated = row["updated"].as_str().unwrap();
        assert!(
            updated.len() == 24 && updated.ends_with('Z') && updated.as_bytes()[19] == b'.',
            "{updated}"
        );
        assert_eq!(row["user_id"], json!(owner.user_id));

        let too_long = obj(
            json!({ "transaction_id": id("t"), "user_id": owner.user_id, "account_id": "a", "date": "2024-01-15", "source": "x".repeat(21) }),
        );
        let error = transaction::TABLE
            .insert(&too_long, None, false)
            .await
            .unwrap_err();
        assert_eq!(
            crate::server::database::client::sqlstate(&error).as_deref(),
            Some("22001")
        );
        let duplicate = obj(json!({ "username": owner.username }));
        let error = user::TABLE
            .insert(&duplicate, None, false)
            .await
            .unwrap_err();
        let db = crate::server::database::client::db_error(&error).unwrap();
        assert_eq!(
            (db.code.as_deref(), db.constraint.as_deref()),
            (Some("23505"), Some("users_username_key"))
        );
        assert!(user::TABLE
            .insert(&duplicate, None, true)
            .await
            .unwrap()
            .is_none());
    })
}

#[test]
fn a_transaction_commits_whole_or_not_at_all() {
    test_database::run(async {
        if !ready().await {
            return;
        }
        let (kept, dropped) = (id("w"), id("w"));
        let kept_id = kept.clone();
        with_transaction(move |tx| {
            Box::pin(async move {
                let row = obj(json!({ "widget_id": kept_id, "label": "in" }));
                WIDGETS.upsert(&row, None, Some(tx), None).await?;
                // A read through the pool does not wait for the transaction.
                assert!(WIDGETS
                    .query_by_ids(&[json!(kept_id)], &[])
                    .await?
                    .is_empty());
                Ok(())
            })
        })
        .await
        .unwrap();
        assert_eq!(widget(&kept).await["label"], json!("in"));

        let dropped_id = dropped.clone();
        let failed: anyhow::Result<()> = with_transaction(move |tx| {
            Box::pin(async move {
                tx.insert(Insert::into("widgets").set("widget_id", dropped_id.as_str()))
                    .await?;
                anyhow::bail!("changed my mind")
            })
        })
        .await;
        assert_eq!(failed.unwrap_err().to_string(), "changed my mind");
        assert!(WIDGETS
            .query_by_ids(&[json!(dropped)], &[])
            .await
            .unwrap()
            .is_empty());
    })
}

#[test]
fn query_in_batches_reads_in_primary_key_order_one_batch_at_a_time() {
    test_database::run(async {
        use futures::StreamExt;
        if !ready().await {
            return;
        }
        let owner = id("u");
        for n in [3, 1, 5, 2, 4] {
            put(json!({ "widget_id": format!("{owner}-{n}"), "user_id": owner })).await;
        }
        WIDGETS
            .soft_delete(&json!(format!("{owner}-5")), None)
            .await
            .unwrap();
        let batches: Vec<Vec<Obj>> = WIDGETS
            .query_in_batches(
                filters! { "user_id" => owner.as_str() },
                SearchFilters::default(),
                2,
            )
            .map(|batch| batch.unwrap())
            .collect()
            .await;
        let ids: Vec<Vec<&str>> = batches
            .iter()
            .map(|batch| {
                batch
                    .iter()
                    .map(|row| {
                        row["widget_id"]
                            .as_str()
                            .unwrap()
                            .rsplit('-')
                            .next()
                            .unwrap()
                    })
                    .collect()
            })
            .collect();
        assert_eq!(ids, [vec!["1", "2"], vec!["3", "4"]]);
    })
}
