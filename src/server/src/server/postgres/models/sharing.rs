use serde_json::json;

use hoie_database_client::OnDelete;

use super::base::{value_of, Check, Column, Constraint, IndexDefinition, Row, Table};
use crate::js::Json;

/// Who shares data with whom. The members of one group read and write each
/// other's rows as their own. A user is in at most one group (the primary
/// key), and a group never has fewer than two members.
pub static MEMBERS_TABLE: Table = Table {
    name: "sharing_members",
    primary_key: "user_id",
    schema: &[
        Column::uuid("user_id")
            .primary_key()
            .references("users", "user_id", OnDelete::Cascade),
        Column::uuid("group_id").not_null(),
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[],
    indexes: &[IndexDefinition::column("group_id")],
    model: "SharingMemberModel",
    checks: &[
        ("user_id", Check::String),
        ("group_id", Check::String),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// `SharingMemberModel.toJSON()`.
pub fn member_to_json(row: &Row) -> Json {
    json!({ "user_id": value_of(row, "user_id"), "group_id": value_of(row, "group_id") })
}

/// An offer to share data that the invitee has not answered yet. Answering it deletes the row.
pub static INVITATIONS_TABLE: Table = Table {
    name: "sharing_invitations",
    primary_key: "invitation_id",
    schema: &[
        Column::uuid("invitation_id")
            .primary_key()
            .default_random_uuid(),
        Column::uuid("inviter_user_id").not_null().references(
            "users",
            "user_id",
            OnDelete::Cascade,
        ),
        Column::uuid("invitee_user_id").not_null().references(
            "users",
            "user_id",
            OnDelete::Cascade,
        ),
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[Constraint::Unique {
        name: "sharing_invitations_pair_unique",
        columns: &["inviter_user_id", "invitee_user_id"],
    }],
    indexes: &[IndexDefinition::column("invitee_user_id")],
    model: "SharingInvitationModel",
    checks: &[
        ("invitation_id", Check::String),
        ("inviter_user_id", Check::String),
        ("invitee_user_id", Check::String),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// `SharingInvitationModel.toJSON()`.
pub fn invitation_to_json(row: &Row) -> Json {
    json!({
        "invitation_id": value_of(row, "invitation_id"),
        "inviter_user_id": value_of(row, "inviter_user_id"),
        "invitee_user_id": value_of(row, "invitee_user_id"),
    })
}

/// An offer to share data sent to an email address rather than to a user, so
/// it reaches whoever signs in with that address, now or later. The address
/// is stored in lower case. The offer lapses at `expires_at`, so an address
/// that changes hands long after it was sent doesn't carry it to the next
/// holder. Answering it deletes the row.
pub static EMAIL_INVITATIONS_TABLE: Table = Table {
    name: "sharing_email_invitations",
    primary_key: "invitation_id",
    schema: &[
        Column::uuid("invitation_id")
            .primary_key()
            .default_random_uuid(),
        Column::uuid("inviter_user_id").not_null().references(
            "users",
            "user_id",
            OnDelete::Cascade,
        ),
        Column::varchar("invitee_email", 255).not_null(),
        Column::timestamp("expires_at").not_null(),
        Column::timestamp("updated").default_now(),
    ],
    constraints: &[Constraint::Unique {
        name: "sharing_email_invitations_pair_unique",
        columns: &["inviter_user_id", "invitee_email"],
    }],
    indexes: &[IndexDefinition::column("invitee_email")],
    model: "SharingEmailInvitationModel",
    checks: &[
        ("invitation_id", Check::String),
        ("inviter_user_id", Check::String),
        ("invitee_email", Check::String),
        ("expires_at", Check::String),
        ("updated", Check::NullableString),
    ],
    supports_soft_delete: false,
};

/// `SharingEmailInvitationModel.toJSON()`.
pub fn email_invitation_to_json(row: &Row) -> Json {
    json!({
        "invitation_id": value_of(row, "invitation_id"),
        "inviter_user_id": value_of(row, "inviter_user_id"),
        "invitee_email": value_of(row, "invitee_email"),
        "expires_at": value_of(row, "expires_at"),
    })
}

// `sharing_user_ids(user)`, the SQL function that answered the user and
// everyone in their sharing group, is `database::sharing_user_ids` (an
// expression) and `database::sharing_ids` (the group read now).

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js::Obj;

    #[test]
    fn rows_answer_their_public_fields() {
        let row: Obj = json!({ "user_id": "u", "group_id": "g", "updated": null })
            .as_object()
            .cloned()
            .unwrap();
        assert_eq!(
            member_to_json(&MEMBERS_TABLE.validate(row).unwrap()),
            json!({ "user_id": "u", "group_id": "g" })
        );
        let row: Obj = json!({ "invitation_id": "i", "inviter_user_id": "a", "invitee_user_id": "b", "updated": "2026-01-01T00:00:00.000Z" })
            .as_object()
            .cloned()
            .unwrap();
        assert_eq!(
            invitation_to_json(&INVITATIONS_TABLE.validate(row).unwrap()),
            json!({ "invitation_id": "i", "inviter_user_id": "a", "invitee_user_id": "b" })
        );
    }

    use super::super::base::{ColumnDefault, ColumnType, Constraint, ModelValidationError};
    use super::super::js_object::testing::obj;
    use crate::server::postgres::client::test_database;

    fn email_invitation_row(overrides: Json) -> Obj {
        let mut row = obj(json!({
            "invitation_id": "inv-e1",
            "inviter_user_id": "u-1",
            "invitee_email": "friend@example.com",
            "expires_at": "2026-12-22T00:00:00.000Z",
            "updated": "2026-11-22T00:00:00.000Z",
        }));
        row.extend(obj(overrides));
        row
    }

    #[test]
    fn the_email_invitations_table_is_keyed_on_a_generated_id_and_holds_one_invitation_per_inviter_and_address(
    ) {
        let table = &EMAIL_INVITATIONS_TABLE;
        assert_eq!(table.name, "sharing_email_invitations");
        assert_eq!(table.primary_key, "invitation_id");
        assert!(matches!(
            table.constraints,
            [Constraint::Unique {
                name: "sharing_email_invitations_pair_unique",
                columns: ["inviter_user_id", "invitee_email"]
            }]
        ));
        let declared: Vec<(&str, ColumnType, bool, Option<ColumnDefault>)> = table
            .schema
            .iter()
            .map(|column| (column.name, column.ty, column.nullable, column.default))
            .collect();
        assert_eq!(
            declared,
            [
                (
                    "invitation_id",
                    ColumnType::Uuid,
                    false,
                    Some(ColumnDefault::RandomUuid)
                ),
                ("inviter_user_id", ColumnType::Uuid, false, None),
                ("invitee_email", ColumnType::Varchar(255), false, None),
                ("expires_at", ColumnType::Timestamp, false, None),
                (
                    "updated",
                    ColumnType::Timestamp,
                    true,
                    Some(ColumnDefault::Now)
                ),
            ]
        );
        assert!(table.schema[0].primary_key);
        let reference = table.schema[1].references.unwrap();
        assert_eq!(
            (reference.table, reference.column, reference.on_delete),
            ("users", "user_id", hoie_database_client::OnDelete::Cascade)
        );
    }

    #[test]
    fn the_email_invitations_table_indexes_the_address_since_the_unique_constraint_serves_lookups_by_inviter(
    ) {
        let [index] = EMAIL_INVITATIONS_TABLE.indexes else {
            panic!("expected one index")
        };
        assert!(matches!(
            index.key,
            super::super::IndexKey::Column("invitee_email")
        ));
        assert!(!index.unique && index.predicate.is_none());
    }

    /// A user of the test database to invite from.
    async fn inviter() -> String {
        let username = format!("inviter-{}", uuid::Uuid::new_v4().simple());
        let row = super::super::user::TABLE
            .insert(&obj(json!({ "username": username })), None, false)
            .await
            .unwrap()
            .unwrap();
        row["user_id"].as_str().unwrap().to_string()
    }

    #[test]
    fn the_email_invitations_table_has_no_is_deleted_column_and_reads_need_none() {
        test_database::run(async {
            assert!(!EMAIL_INVITATIONS_TABLE.supports_soft_delete);
            assert_eq!(
                EMAIL_INVITATIONS_TABLE.columns(),
                [
                    "invitation_id",
                    "inviter_user_id",
                    "invitee_email",
                    "expires_at",
                    "updated"
                ]
            );
            if !test_database::ready().await {
                return;
            }
            let inviter = inviter().await;
            let data = obj(
                json!({ "inviter_user_id": inviter, "invitee_email": "friend@example.com", "expires_at": "2026-12-22T00:00:00.000Z" }),
            );
            EMAIL_INVITATIONS_TABLE
                .insert(&data, None, false)
                .await
                .unwrap();
            let rows = EMAIL_INVITATIONS_TABLE
                .query(
                    crate::filters! { "inviter_user_id" => inviter.as_str() },
                    Default::default(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["expires_at"], json!("2026-12-22T00:00:00.000Z"));
        })
    }

    #[test]
    fn an_email_invitation_upsert_finds_the_row_by_inviter_and_address_and_rewrites_only_what_it_is_told_to(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let inviter = inviter().await;
            let first = obj(
                json!({ "inviter_user_id": inviter, "invitee_email": "friend@example.com", "expires_at": "2026-12-22T00:00:00.000Z" }),
            );
            let conflict: &[&str] = &["inviter_user_id", "invitee_email"];
            let created = EMAIL_INVITATIONS_TABLE
                .upsert(&first, Some(&["expires_at"]), None, Some(conflict))
                .await
                .unwrap()
                .unwrap();
            let again = obj(
                json!({ "inviter_user_id": inviter, "invitee_email": "friend@example.com", "expires_at": "2027-01-05T00:00:00.000Z" }),
            );
            let renewed = EMAIL_INVITATIONS_TABLE
                .upsert(&again, Some(&["expires_at"]), None, Some(conflict))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(renewed["invitation_id"], created["invitation_id"]);
            assert_eq!(renewed["expires_at"], json!("2027-01-05T00:00:00.000Z"));
        })
    }

    #[test]
    fn an_email_invitation_answers_the_id_the_inviter_the_address_and_the_lapse_time_and_drops_the_timestamp(
    ) {
        let invitation = EMAIL_INVITATIONS_TABLE
            .validate(email_invitation_row(json!({})))
            .unwrap();
        assert_eq!(
            email_invitation_to_json(&invitation),
            json!({
                "invitation_id": "inv-e1",
                "inviter_user_id": "u-1",
                "invitee_email": "friend@example.com",
                "expires_at": "2026-12-22T00:00:00.000Z",
            })
        );
        assert_eq!(
            invitation.get("updated"),
            Some(&json!("2026-11-22T00:00:00.000Z"))
        );
    }

    #[test]
    fn an_email_invitation_row_with_a_malformed_column_is_refused_naming_each_one() {
        let error = EMAIL_INVITATIONS_TABLE
            .validate(email_invitation_row(
                json!({ "invitee_email": null, "expires_at": 3 }),
            ))
            .unwrap_err();
        let error = error.downcast_ref::<ModelValidationError>().unwrap();
        assert_eq!(
            error.errors,
            ["invitee_email: null (object)", "expires_at: 3 (number)"]
        );
    }
}
