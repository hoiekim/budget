//! Data sharing between users.
//!
//! A sharing change's result is a [`SharingOutcome<T>`]: `Shared(T)` or
//! `Refused(message)`. Each change that reads before it writes runs in one
//! exclusive transaction, the database's only writer while it lasts, so no
//! other change can slip between its checks and its writes.

use std::collections::HashMap;

use hoie_database_client::{col, now, scalar, val, Delete, Expr, KeyRange, Query, Update, Value};
use serde_json::json;

use crate::common::constants::DEMO_USERNAME;
use crate::filters;
use crate::js::{truthy_opt, JsDate, Json, Obj};
use crate::server::postgres::client::{or_pool, pool, with_transaction, Executor};
use crate::server::postgres::database::{live_in, shared_with_expr, sharing_ids, SearchFilters};
use crate::server::postgres::models::base::{str_of, value_of};
use crate::server::postgres::models::sharing::{
    EMAIL_INVITATIONS_TABLE, INVITATIONS_TABLE, MEMBERS_TABLE,
};
use crate::server::postgres::models::user::{self, MaskedUser};
use crate::server::postgres::models::{transaction, transaction_pair, Table};
use crate::server::validation::js_trim;

/// How long an invitation sent to an email address stays open: 30 days.
pub const EMAIL_INVITATION_LIFETIME_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// What a sharing change answers: done, with what it produced, or refused with the reason.
#[derive(Clone, Debug, PartialEq)]
pub enum SharingOutcome<T> {
    Shared(T),
    Refused(String),
}

/// Whom an invitation went to: a user, or an email address nobody may have signed in with yet.
#[derive(Clone, Debug, PartialEq)]
pub enum SharingInvitee {
    User(MaskedUser),
    Email(String),
}

impl SharingInvitee {
    pub fn to_json(&self) -> Json {
        match self {
            SharingInvitee::User(user) => user.to_json(),
            SharingInvitee::Email(email) => json!({ "email": email }),
        }
    }
}

/// An unanswered invitation, with both people named.
#[derive(Clone, Debug, PartialEq)]
pub struct SharingInvitation {
    pub invitation_id: String,
    pub inviter: MaskedUser,
    /// The user it was sent to. One sent to an email address names the
    /// address to the inviter's group, and names the user it reached to that
    /// user.
    pub invitee: SharingInvitee,
    /// When an invitation sent to an email address lapses. One sent to a user never does.
    pub expires_at: Option<Json>,
}

impl SharingInvitation {
    pub fn to_json(&self) -> Json {
        let mut invitation = json!({ "invitation_id": self.invitation_id, "inviter": self.inviter.to_json(), "invitee": self.invitee.to_json() });
        if let (Some(expires_at), Json::Object(fields)) = (&self.expires_at, &mut invitation) {
            fields.insert("expires_at".into(), expires_at.clone());
        }
        invitation
    }
}

const DEMO_REFUSAL: &str = "The demo account can't share data.";

fn masked(row: &Obj, user_id: &str, username: &str) -> MaskedUser {
    MaskedUser {
        user_id: str_of(row, user_id).to_string(),
        username: str_of(row, username).to_string(),
    }
}

fn to_invitation(row: &Obj) -> SharingInvitation {
    SharingInvitation {
        invitation_id: str_of(row, "invitation_id").to_string(),
        inviter: masked(row, "inviter_user_id", "inviter_username"),
        invitee: SharingInvitee::User(masked(row, "invitee_user_id", "invitee_username")),
        expires_at: None,
    }
}

/// The invitations to users by inviter: the leading column of the pair's unique index.
const INVITATIONS_BY_INVITER: &str = "sharing_invitations_pair_unique";
const INVITATIONS_BY_INVITEE: &str = "idx_sharing_invitations_invitee_user_id";
/// The invitations to addresses by inviter: the leading column of the pair's unique index.
const EMAIL_INVITATIONS_BY_INVITER: &str = "sharing_email_invitations_pair_unique";
const EMAIL_INVITATIONS_BY_ADDRESS: &str = "idx_sharing_email_invitations_invitee_email";
const MEMBERS_BY_GROUP: &str = "idx_sharing_members_group_id";
/// The users by `lower(email)`, those with an address.
const USERS_BY_ADDRESS: &str = "idx_users_lower_email";
const PAIRS_BY_OWNER: &str = "idx_transaction_pairs_user_id_updated";

/// A user id as the value of a user id column: an error (22P02) when it is
/// not a uuid, as Postgres refused one.
fn user_value(user_id: &str) -> anyhow::Result<Expr> {
    Ok(val(user::TABLE.value("user_id", &json!(user_id))?))
}

/// `values` as one list of `table.column`'s values, for `in_list`.
fn value_list(table: &Table, column: &str, values: &[Json]) -> anyhow::Result<Expr> {
    let values = values
        .iter()
        .map(|value| table.value(column, value))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(val(Value::List(values)))
}

/// One range per value, of an index whose leading column is `table.column`:
/// `column = ANY(values)` read through the index.
fn key_ranges(table: &Table, column: &str, values: &[Json]) -> anyhow::Result<Vec<KeyRange>> {
    values
        .iter()
        .map(|value| Ok(KeyRange::eq([val(table.value(column, value)?)])))
        .collect()
}

/// An invitation to a user that the user `viewer` names may answer or
/// withdraw: sent to them, or sent from their group. The group is a
/// subquery: for a statement that reaches the invitation by its key.
fn invitation_concerns(viewer: &str) -> anyhow::Result<Expr> {
    Ok(col("invitee_user_id")
        .eq(user_value(viewer)?)
        .or(shared_with_expr("inviter_user_id", viewer)?))
}

/// The address of the user `viewer` names, folded the way invited addresses
/// are stored; NULL when they have none.
fn own_email(viewer: Expr) -> Expr {
    scalar(
        Query::table(user::TABLE.name)
            .alias("viewer")
            .key([viewer])
            .select("email", col("viewer.email").lower()),
    )
}

/// An email invitation (`e`) sent to the address of the user `viewer`
/// names, and not lapsed.
fn email_invitation_open_to(viewer: Expr) -> Expr {
    col("e.invitee_email")
        .eq(own_email(viewer))
        .and(col("e.expires_at").gt(now()))
}

/// An email invitation (`e`) the user may withdraw, sent from their group,
/// lapsed or not; or one they may answer, open and sent to their address.
/// Subqueries: for a statement that reaches the invitation by its key.
fn email_invitation_concerns(viewer: &str) -> anyhow::Result<Expr> {
    Ok(shared_with_expr("e.inviter_user_id", viewer)?
        .or(email_invitation_open_to(user_value(viewer)?)))
}

/// Only the inviter's group learns the address; the user it reached sees it
/// addressed to them. `sent`: sent from the reader's group, else to the
/// reader's address.
fn to_email_invitation(reader: &MaskedUser, row: &Obj) -> SharingInvitation {
    SharingInvitation {
        invitation_id: str_of(row, "invitation_id").to_string(),
        inviter: masked(row, "inviter_user_id", "inviter_username"),
        invitee: if truthy_opt(row.get("sent")) {
            SharingInvitee::Email(str_of(row, "invitee_email").to_string())
        } else {
            SharingInvitee::User(reader.clone())
        },
        expires_at: Some(value_of(row, "expires_at")),
    }
}

/// The user and everyone in their sharing group: the others, then the user.
pub async fn get_sharing_user_ids(
    user_id: &str,
    client: Option<&dyn Executor>,
) -> anyhow::Result<Vec<String>> {
    let ids = sharing_ids(or_pool(client), user_id).await?;
    Ok(ids
        .iter()
        .map(|id| id.as_str().unwrap_or_default().to_string())
        .collect())
}

/// Everyone in the group of the user `viewer` names, the user included, by
/// username; nobody when they are in none.
fn group_members(viewer: &str) -> anyhow::Result<Query> {
    Ok(Query::table(MEMBERS_TABLE.name)
        .alias("own")
        .key([user_value(viewer)?])
        .join(
            Query::table(MEMBERS_TABLE.name)
                .alias("m")
                .index(MEMBERS_BY_GROUP, KeyRange::eq([col("own.group_id")])),
        )
        .join(
            Query::table(user::TABLE.name)
                .alias("u")
                .key([col("m.user_id")]),
        )
        .select("user_id", col("u.user_id"))
        .select("username", col("u.username"))
        // By the name's bytes: there are no collations, where Postgres
        // sorted by the database's.
        .order_by(col("u.username")))
}

/// The rows of `parts`, each invitation once, by `column` and then by id.
/// SQL reads them in one statement, `a OR b` over two indexes; here each
/// index is read on its own and this merges the parts, sorting as the
/// server sorts: text by its bytes, and a uuid by its bytes, which is the
/// order of its lowercase text.
fn merged(parts: Vec<Vec<Obj>>, column: &str) -> Vec<Obj> {
    let mut rows: Vec<Obj> = Vec::new();
    for row in parts.into_iter().flatten() {
        if !rows
            .iter()
            .any(|kept| kept.get("invitation_id") == row.get("invitation_id"))
        {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| {
        str_of(a, column)
            .cmp(str_of(b, column))
            .then_with(|| str_of(a, "invitation_id").cmp(str_of(b, "invitation_id")))
    });
    rows
}

/// The invitations to users that concern the user `viewer` names, whose
/// group is `group`: sent to them, or sent by anyone in the group; by
/// invitee's username, then by id.
async fn invitations_concerning(viewer: &str, group: &[Json]) -> anyhow::Result<Vec<Obj>> {
    let named = |invitations: Query| {
        invitations
            .alias("i")
            .join(
                Query::table(user::TABLE.name)
                    .alias("inviter")
                    .key([col("i.inviter_user_id")]),
            )
            .join(
                Query::table(user::TABLE.name)
                    .alias("invitee")
                    .key([col("i.invitee_user_id")]),
            )
            .select("invitation_id", col("i.invitation_id"))
            .select("inviter_user_id", col("inviter.user_id"))
            .select("inviter_username", col("inviter.username"))
            .select("invitee_user_id", col("invitee.user_id"))
            .select("invitee_username", col("invitee.username"))
    };
    let received = named(
        Query::table(INVITATIONS_TABLE.name)
            .index(INVITATIONS_BY_INVITEE, KeyRange::eq([user_value(viewer)?])),
    );
    let sent = named(Query::table(INVITATIONS_TABLE.name).index_ranges(
        INVITATIONS_BY_INVITER,
        key_ranges(&INVITATIONS_TABLE, "inviter_user_id", group)?,
    ));
    let (received, sent) = futures::join!(pool().rows(received.into()), pool().rows(sent.into()));
    Ok(merged(vec![received?, sent?], "invitee_username"))
}

/// The invitations to email addresses that concern the user `viewer` names,
/// whose group is `group`: sent by anyone in the group, lapsed or not, or
/// open and sent to the user's address; each saying whether it was `sent`
/// from the group. By address, then by id.
async fn email_invitations_concerning(viewer: &str, group: &[Json]) -> anyhow::Result<Vec<Obj>> {
    let from_group = value_list(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", group)?;
    let named = |invitations: Query| {
        invitations
            .join(
                Query::table(user::TABLE.name)
                    .alias("inviter")
                    .key([col("e.inviter_user_id")]),
            )
            .select("invitation_id", col("e.invitation_id"))
            .select("invitee_email", col("e.invitee_email"))
            .select("expires_at", col("e.expires_at"))
            .select("inviter_user_id", col("inviter.user_id"))
            .select("inviter_username", col("inviter.username"))
            .select("sent", col("e.inviter_user_id").in_list(from_group.clone()))
    };
    let sent = named(
        Query::table(EMAIL_INVITATIONS_TABLE.name)
            .alias("e")
            .index_ranges(
                EMAIL_INVITATIONS_BY_INVITER,
                key_ranges(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", group)?,
            ),
    );
    // The user's own row leads to the invitations to their address; without
    // an address there are none, as a NULL key finds no row.
    let received = named(
        Query::table(user::TABLE.name)
            .alias("viewer")
            .key([user_value(viewer)?])
            .join(
                Query::table(EMAIL_INVITATIONS_TABLE.name)
                    .alias("e")
                    .index(
                        EMAIL_INVITATIONS_BY_ADDRESS,
                        KeyRange::eq([col("viewer.email").lower()]),
                    )
                    .filter(col("e.expires_at").gt(now())),
            ),
    );
    let (sent, received) = futures::join!(pool().rows(sent.into()), pool().rows(received.into()));
    Ok(merged(vec![sent?, received?], "invitee_email"))
}

/// Everyone in the user's sharing group, the user included (empty while they
/// share with nobody), and the unanswered invitations sent to the user or to
/// their email address, or sent by the user or anyone in their group.
pub async fn get_sharing(user: &MaskedUser) -> anyhow::Result<Json> {
    let group = sharing_ids(pool(), &user.user_id).await?;
    let (members, invitations, email_invitations) = futures::join!(
        pool().rows(group_members(&user.user_id)?.into()),
        invitations_concerning(&user.user_id, &group),
        email_invitations_concerning(&user.user_id, &group),
    );
    let (members, invitations, email_invitations) = (members?, invitations?, email_invitations?);
    Ok(to_sharing(user, &members, &invitations, &email_invitations))
}

/// What [`get_sharing`] answers, from its three reads: invitations to users
/// first, then invitations to addresses.
fn to_sharing(
    reader: &MaskedUser,
    members: &[Obj],
    invitations: &[Obj],
    email_invitations: &[Obj],
) -> Json {
    let invitations = invitations.iter().map(to_invitation).chain(
        email_invitations
            .iter()
            .map(|row| to_email_invitation(reader, row)),
    );
    json!({
        "members": members.iter().map(|row| masked(row, "user_id", "username").to_json()).collect::<Vec<_>>(),
        "invitations": invitations.map(|invitation| invitation.to_json()).collect::<Vec<_>>(),
    })
}

/// The owner of a row the user may act on: the user or someone in their
/// sharing group. `None` when the row is deleted, missing, or belongs to
/// anyone else. A row written under a parent row takes the parent's owner, so
/// that a connection or a budget leaves a sharing group with everything in it.
pub async fn get_row_owner(
    user: &MaskedUser,
    table: &Table,
    id: &str,
) -> anyhow::Result<Option<MaskedUser>> {
    let mut rows = Query::table(table.name)
        .alias("r")
        .key([val(table.value(table.primary_key, &json!(id))?)])
        .filter(shared_with_expr("r.user_id", &user.user_id)?);
    if table.supports_soft_delete {
        rows = rows.filter(live_in("r"));
    }
    let owner = rows
        .join(
            Query::table(user::TABLE.name)
                .alias("u")
                .key([col("r.user_id")]),
        )
        .select("user_id", col("u.user_id"))
        .select("username", col("u.username"));
    let row = pool().first(owner.into()).await?;
    Ok(row.map(|row| masked(&row, "user_id", "username")))
}

/// Invites the user `username` names to share data. Inviting someone twice
/// answers with the invitation that is already open.
pub async fn invite_to_share(
    user: &MaskedUser,
    username: &str,
) -> anyhow::Result<SharingOutcome<SharingInvitation>> {
    let refuse = |message: String| Ok(SharingOutcome::Refused(message));
    if user.username == DEMO_USERNAME || username == DEMO_USERNAME {
        return refuse(DEMO_REFUSAL.to_string());
    }
    let Some(invitee) = user::TABLE
        .query_one(filters! { "username" => username })
        .await?
    else {
        return refuse("No user has that username.".to_string());
    };
    let invitee = user::to_masked_user(&invitee);
    if invitee.user_id == user.user_id {
        return refuse("You can't invite yourself.".to_string());
    }

    let group_ids = get_sharing_user_ids(&user.user_id, None).await?;
    if group_ids.contains(&invitee.user_id) {
        return refuse(format!("You already share data with {}.", invitee.username));
    }

    let crossing = INVITATIONS_TABLE
        .query_one(filters! { "inviter_user_id" => invitee.user_id.as_str(), "invitee_user_id" => user.user_id.as_str() })
        .await?;
    if crossing.is_some() {
        return refuse(format!(
            "{} already invited you. Accept that invitation.",
            invitee.username
        ));
    }

    let mut data = Obj::new();
    data.insert("inviter_user_id".into(), json!(user.user_id));
    data.insert("invitee_user_id".into(), json!(invitee.user_id));
    INVITATIONS_TABLE
        .insert(&data, Some(&["invitation_id"]), true)
        .await?;
    let invitations = INVITATIONS_TABLE
        .query(
            filters! { "inviter_user_id" => user.user_id.as_str(), "invitee_user_id" => invitee.user_id.as_str() },
            SearchFilters::default(),
            None,
        )
        .await?;
    let Some(invitation) = invitations.first() else {
        anyhow::bail!("The invitation was withdrawn while it was being sent.");
    };
    Ok(SharingOutcome::Shared(SharingInvitation {
        invitation_id: str_of(invitation, "invitation_id").to_string(),
        inviter: user.clone(),
        invitee: SharingInvitee::User(invitee),
        expires_at: None,
    }))
}

/// The most invitations to email addresses one user keeps, open and lapsed
/// together. Nothing deletes a lapsed one but its group, and every member
/// reads them all on every sync, so the number has to stop somewhere.
pub const EMAIL_INVITATIONS_PER_USER: usize = 20;

/// An invitation sent to an email address, and the user who has the address,
/// if anyone does, for the event that tells them. That user never goes back
/// to the inviter.
#[derive(Clone, Debug, PartialEq)]
pub struct EmailInvitationSent {
    pub invitation: SharingInvitation,
    pub invitee_user_id: Option<String>,
}

/// Invites whoever signs in with `email` to share data: the user who has that
/// address now, or one who signs up with it before the invitation lapses. It
/// answers alike whether anyone has the address yet, in what it says and in
/// the statements it runs, so it can't be used to learn who has an account.
/// Inviting an address again keeps the invitation and restarts its time.
pub async fn invite_by_email(
    user: &MaskedUser,
    email: &str,
) -> anyhow::Result<SharingOutcome<EmailInvitationSent>> {
    if user.username == DEMO_USERNAME {
        return Ok(SharingOutcome::Refused(DEMO_REFUSAL.to_string()));
    }
    let invitee_email = js_trim(email).to_lowercase();

    let holder_lookup = SearchFilters {
        equals_ignoring_case: Some(("email".to_string(), invitee_email.clone())),
        limit: Some(1),
        ..Default::default()
    };
    let (holders, group_ids) = futures::join!(
        user::TABLE.query(Vec::new(), holder_lookup, None),
        get_sharing_user_ids(&user.user_id, None)
    );
    let (holders, group_ids) = (holders?, group_ids?);
    let holder = holders.first().map(user::to_masked_user);
    if let Some(holder) = &holder {
        if holder.user_id == user.user_id {
            return Ok(SharingOutcome::Refused(
                "You can't invite yourself.".to_string(),
            ));
        }
        if group_ids.contains(&holder.user_id) {
            return Ok(SharingOutcome::Refused(format!(
                "You already share data with {}.",
                holder.username
            )));
        }
    }

    let (user, invitee_user_id) = (user.clone(), holder.map(|holder| holder.user_id));
    with_transaction(move |client| {
        Box::pin(async move {
            send_email_invitation(client, &user, &invitee_email, invitee_user_id).await
        })
    })
    .await
}

/// The writing half of [`invite_by_email`], in its transaction: under the
/// cap, the invitation from `user` to `invitee_email`, new or renewed. The
/// transaction is the only writer, so two sends at once can't both pass the
/// cap.
async fn send_email_invitation(
    client: &dyn Executor,
    user: &MaskedUser,
    invitee_email: &str,
    invitee_user_id: Option<String>,
) -> anyhow::Result<SharingOutcome<EmailInvitationSent>> {
    let sent = EMAIL_INVITATIONS_TABLE
        .query(
            filters! { "inviter_user_id" => user.user_id.as_str() },
            SearchFilters::default(),
            Some(client),
        )
        .await?;
    let others = sent
        .iter()
        .filter(|invitation| value_of(invitation, "invitee_email") != json!(invitee_email))
        .count();
    if others >= EMAIL_INVITATIONS_PER_USER {
        return Ok(SharingOutcome::Refused(format!(
            "You have {EMAIL_INVITATIONS_PER_USER} invitations sent to email addresses. Withdraw one before sending another."
        )));
    }

    let expires_at = JsDate::from_ms(JsDate::now_ms() + EMAIL_INVITATION_LIFETIME_MS).to_json();
    let mut data = Obj::new();
    data.insert("inviter_user_id".into(), json!(user.user_id));
    data.insert("invitee_email".into(), json!(invitee_email));
    data.insert("expires_at".into(), expires_at);
    let row = EMAIL_INVITATIONS_TABLE
        .upsert(
            &data,
            Some(&["expires_at"]),
            Some(client),
            Some(&["inviter_user_id", "invitee_email"]),
        )
        .await?;
    // A conflict updates the row, so the statement always answers one.
    let invitation = EMAIL_INVITATIONS_TABLE.validate(row.unwrap_or_default())?;
    Ok(SharingOutcome::Shared(EmailInvitationSent {
        invitation: SharingInvitation {
            invitation_id: str_of(&invitation, "invitation_id").to_string(),
            inviter: user.clone(),
            invitee: SharingInvitee::Email(str_of(&invitation, "invitee_email").to_string()),
            expires_at: Some(value_of(&invitation, "expires_at")),
        },
        invitee_user_id,
    }))
}

/// Declines an invitation sent to the user or to their address, or withdraws
/// one the user or anyone in their group sent. Answers who it was between, or
/// `None` when the user has no such invitation. An email invitation is
/// between its inviter and whoever has the address, when anyone does.
pub async fn delete_sharing_invitation(
    user: &MaskedUser,
    invitation_id: &str,
) -> anyhow::Result<Option<Vec<String>>> {
    let invitation_id = json!(invitation_id);
    let to_user = Delete::from(INVITATIONS_TABLE.name)
        .key([val(
            INVITATIONS_TABLE.value("invitation_id", &invitation_id)?
        )])
        .filter(invitation_concerns(&user.user_id)?)
        .returning(["inviter_user_id", "invitee_user_id"]);
    if let Some(row) = pool().first(to_user.into()).await? {
        return Ok(Some(vec![
            str_of(&row, "inviter_user_id").to_string(),
            str_of(&row, "invitee_user_id").to_string(),
        ]));
    }

    // Whoever has the address, looked up as the row goes.
    let holder = scalar(
        Query::table(user::TABLE.name)
            .alias("u")
            .index(USERS_BY_ADDRESS, KeyRange::eq([col("e.invitee_email")]))
            .select("user_id", col("u.user_id")),
    );
    let to_address = Delete::rows(
        Query::table(EMAIL_INVITATIONS_TABLE.name)
            .alias("e")
            .key([val(
                EMAIL_INVITATIONS_TABLE.value("invitation_id", &invitation_id)?
            )])
            .filter(email_invitation_concerns(&user.user_id)?),
    )
    .returning(["inviter_user_id"])
    .returning_expr("invitee_user_id", holder);
    let Some(row) = pool().first(to_address.into()).await? else {
        return Ok(None);
    };
    let mut affected_user_ids = vec![str_of(&row, "inviter_user_id").to_string()];
    if truthy_opt(row.get("invitee_user_id")) {
        affected_user_ids.push(str_of(&row, "invitee_user_id").to_string());
    }
    Ok(Some(affected_user_ids))
}

/// The inviter of the invitation `invitation_id` names, when the user
/// `viewer` names may accept it: sent to them, or open, sent to their
/// address, and not by themself (an address that has since become the
/// inviter's own can't join them to themself). SQL asks both tables in one
/// statement, a `UNION ALL`; there is no union here, so the invitation to a
/// user is looked for first, then the one to an address.
async fn find_open_invitation(
    client: &dyn Executor,
    invitation_id: &str,
    viewer: &str,
) -> anyhow::Result<Option<String>> {
    let invitation_id = json!(invitation_id);
    let to_user = Query::table(INVITATIONS_TABLE.name)
        .key([val(
            INVITATIONS_TABLE.value("invitation_id", &invitation_id)?
        )])
        .filter(col("invitee_user_id").eq(user_value(viewer)?))
        .columns(["inviter_user_id"]);
    if let Some(row) = client.first(to_user.into()).await? {
        return Ok(Some(str_of(&row, "inviter_user_id").to_string()));
    }
    let to_address = Query::table(EMAIL_INVITATIONS_TABLE.name)
        .alias("e")
        .key([val(
            EMAIL_INVITATIONS_TABLE.value("invitation_id", &invitation_id)?
        )])
        .filter(col("e.inviter_user_id").ne(user_value(viewer)?))
        .filter(email_invitation_open_to(user_value(viewer)?))
        .select("inviter_user_id", col("e.inviter_user_id"));
    Ok(client
        .first(to_address.into())
        .await?
        .map(|row| str_of(&row, "inviter_user_id").to_string()))
}

/// The invitations to users settled once `members` are one group: any
/// between two of them.
fn settled_invitations(members: &[Json]) -> anyhow::Result<Delete> {
    Ok(Delete::rows(
        Query::table(INVITATIONS_TABLE.name)
            .index_ranges(
                INVITATIONS_BY_INVITER,
                key_ranges(&INVITATIONS_TABLE, "inviter_user_id", members)?,
            )
            .filter(INVITATIONS_TABLE.in_list("invitee_user_id", members)?),
    ))
}

/// The invitations to addresses settled once `members` are one group: any
/// from one of them to the address of another.
fn settled_email_invitations(members: &[Json]) -> anyhow::Result<Delete> {
    Ok(Delete::rows(
        Query::table(EMAIL_INVITATIONS_TABLE.name)
            .alias("e")
            .index_ranges(
                EMAIL_INVITATIONS_BY_INVITER,
                key_ranges(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", members)?,
            )
            .join(
                Query::table(user::TABLE.name)
                    .alias("u")
                    .index(USERS_BY_ADDRESS, KeyRange::eq([col("e.invitee_email")]))
                    .filter(col("u.user_id").in_list(value_list(
                        &user::TABLE,
                        "user_id",
                        members,
                    )?)),
            ),
    ))
}

/// Accepts an invitation sent to the user or to their address: they join the
/// inviter's sharing group, which is created when the inviter shared with
/// nobody yet. From then on every member reads and writes every other
/// member's data. Answers who the change reaches: everyone now in the group.
pub async fn accept_sharing_invitation(
    user: &MaskedUser,
    invitation_id: &str,
) -> anyhow::Result<SharingOutcome<Vec<String>>> {
    if user.username == DEMO_USERNAME {
        return Ok(SharingOutcome::Refused(DEMO_REFUSAL.to_string()));
    }
    let (user, invitation_id) = (user.clone(), invitation_id.to_string());
    with_transaction(move |client| {
        Box::pin(async move {
            let client: &dyn Executor = client;
            // No lock on the memberships: the transaction is the only writer.
            let Some(inviter_user_id) =
                find_open_invitation(client, &invitation_id, &user.user_id).await?
            else {
                return Ok(SharingOutcome::Refused(
                    "That invitation is no longer open.".to_string(),
                ));
            };

            let memberships = MEMBERS_TABLE
                .query(
                    Vec::new(),
                    SearchFilters {
                        in_filters: vec![(
                            "user_id".to_string(),
                            vec![json!(user.user_id), json!(inviter_user_id)],
                        )],
                        ..Default::default()
                    },
                    Some(client),
                )
                .await?;
            let group_of: HashMap<String, String> = memberships
                .iter()
                .map(|member| {
                    (
                        str_of(member, "user_id").to_string(),
                        str_of(member, "group_id").to_string(),
                    )
                })
                .collect();
            if group_of.contains_key(&user.user_id) {
                return Ok(SharingOutcome::Refused(
                    "Stop sharing with your current group before joining another.".to_string(),
                ));
            }

            let group_id = group_of
                .get(&inviter_user_id)
                .cloned()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let member = |user_id: &str| -> Obj {
                let mut row = Obj::new();
                row.insert("user_id".into(), json!(user_id));
                row.insert("group_id".into(), json!(group_id));
                row
            };
            MEMBERS_TABLE
                .upsert_many(
                    &[member(&inviter_user_id), member(&user.user_id)],
                    Some(&[]),
                    Some(client),
                )
                .await?;

            // The group as the transaction sees it, the two just added included.
            let members = sharing_ids(client, &user.user_id).await?;
            // The accepted invitation, and any other between two people who now
            // share, whether it named the user or their address.
            client.delete(settled_invitations(&members)?).await?;
            client.delete(settled_email_invitations(&members)?).await?;

            Ok(SharingOutcome::Shared(
                members
                    .iter()
                    .map(|id| id.as_str().unwrap_or_default().to_string())
                    .collect(),
            ))
        })
    })
    .await
}

/// Takes `member_user_id` out of the user's sharing group: the user leaving,
/// or the user removing someone else. Everyone keeps the rows they own. A
/// group left with one member is dissolved, and a transfer pair with one side
/// on each side of the split is deleted the way a pair is when one of its
/// transactions is, since neither side could see or replace it any more.
/// Answers who the change reaches: everyone who was in the group.
pub async fn remove_sharing_member(
    user: &MaskedUser,
    member_user_id: &str,
) -> anyhow::Result<SharingOutcome<Vec<String>>> {
    let (user, member_user_id) = (user.clone(), member_user_id.to_string());
    with_transaction(move |client| {
        Box::pin(async move {
            let client: &dyn Executor = client;
            // No lock on the memberships: the transaction is the only writer.
            let former = get_sharing_user_ids(&user.user_id, Some(client)).await?;
            if former.len() < 2 || !former.contains(&member_user_id) {
                return Ok(SharingOutcome::Refused(
                    "You don't share data with that user.".to_string(),
                ));
            }

            let former_ids: Vec<Json> = former.iter().map(|id| json!(id)).collect();
            let leaving: Vec<Json> = if former.len() == 2 {
                former_ids.clone()
            } else {
                vec![json!(member_user_id)]
            };
            let leaving = leaving
                .iter()
                .map(|id| Ok([val(MEMBERS_TABLE.value("user_id", id)?)]))
                .collect::<anyhow::Result<Vec<_>>>()?;
            client
                .delete(Delete::rows(Query::table(MEMBERS_TABLE.name).keys(leaving)))
                .await?;

            // `UPDATE transaction_pairs pair … FROM transactions a, transactions b`:
            // a live pair of the former group is split when exactly one of its
            // halves is the leaving member's.
            let leaver = val(transaction::TABLE.value("user_id", &json!(member_user_id))?);
            let split = Query::table(transaction_pair::TABLE.name)
                .alias("pair")
                .index_ranges(
                    PAIRS_BY_OWNER,
                    key_ranges(&transaction_pair::TABLE, "user_id", &former_ids)?,
                )
                .join(
                    Query::table(transaction::TABLE.name)
                        .alias("a")
                        .key([col("pair.transaction_id_a")]),
                )
                .join(
                    Query::table(transaction::TABLE.name)
                        .alias("b")
                        .key([col("pair.transaction_id_b")]),
                )
                .filter(live_in("pair"))
                .filter(
                    col("a.user_id")
                        .eq(leaver.clone())
                        .ne(col("b.user_id").eq(leaver)),
                );
            client
                .update(
                    Update::rows(split)
                        .set("is_deleted", true)
                        .set("updated", now()),
                )
                .await?;

            Ok(SharingOutcome::Shared(former))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::items::testing::{new_user, obj, share, unique_id};
    use super::*;
    use crate::server::postgres::client::{sqlstate, test_database};
    use crate::server::postgres::models::{account, UpdateArgs};

    fn person(name: &str) -> MaskedUser {
        MaskedUser {
            user_id: format!("u-{name}"),
            username: name.to_string(),
        }
    }

    // "getSharing", what it makes of its reads.

    fn email_row(invitation_id: &str, inviter: &MaskedUser, sent: bool) -> Obj {
        obj(json!({
            "invitation_id": invitation_id,
            "invitee_email": "friend@example.com",
            "expires_at": "2026-12-22T00:00:00.000Z",
            "inviter_user_id": inviter.user_id,
            "inviter_username": inviter.username,
            "sent": sent,
        }))
    }

    #[test]
    fn names_the_address_of_an_email_invitation_the_group_sent_and_the_user_reading_one_sent_to_their_address(
    ) {
        let (alice, bob, dave) = (person("alice"), person("bob"), person("dave"));
        let members = [obj(alice.to_json()), obj(bob.to_json())];
        let emails = [
            email_row("inv-sent", &bob, true),
            email_row("inv-received", &dave, false),
        ];
        assert_eq!(
            to_sharing(&alice, &members, &[], &emails),
            json!({
                "members": [alice.to_json(), bob.to_json()],
                "invitations": [
                    {
                        "invitation_id": "inv-sent",
                        "inviter": bob.to_json(),
                        "invitee": { "email": "friend@example.com" },
                        "expires_at": "2026-12-22T00:00:00.000Z",
                    },
                    {
                        "invitation_id": "inv-received",
                        "inviter": dave.to_json(),
                        "invitee": alice.to_json(),
                        "expires_at": "2026-12-22T00:00:00.000Z",
                    },
                ],
            })
        );
    }

    #[test]
    fn lists_invitations_to_users_before_invitations_to_addresses_and_gives_only_these_a_lapse_time(
    ) {
        let alice = person("alice");
        let to_user = obj(json!({
            "invitation_id": "inv-user",
            "inviter_user_id": "u-alice",
            "inviter_username": "alice",
            "invitee_user_id": "u-carol",
            "invitee_username": "carol",
        }));
        let sharing = to_sharing(
            &alice,
            &[],
            &[to_user],
            &[email_row("inv-email", &alice, true)],
        );
        let invitations = sharing["invitations"].as_array().unwrap();
        assert_eq!(
            invitations[0],
            json!({ "invitation_id": "inv-user", "inviter": alice.to_json(), "invitee": person("carol").to_json() })
        );
        assert_eq!(invitations[1]["invitation_id"], json!("inv-email"));
        // The keys keep their order, which is what the response shows.
        let keys: Vec<&String> = invitations[1].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["invitation_id", "inviter", "invitee", "expires_at"]);
    }

    #[test]
    fn answers_empty_lists_for_a_user_who_shares_with_nobody_and_has_no_invitation() {
        assert_eq!(
            to_sharing(&person("alice"), &[], &[], &[]),
            json!({ "members": [], "invitations": [] })
        );
    }

    #[test]
    fn merges_the_reads_of_each_index_keeping_each_invitation_once_by_the_column_then_by_id() {
        let row =
            |id: &str, name: &str| obj(json!({ "invitation_id": id, "invitee_username": name }));
        let parts = vec![
            vec![row("b", "carol"), row("a", "dave")],
            vec![row("b", "carol"), row("c", "Carol"), row("a2", "dave")],
        ];
        let merged = merged(parts, "invitee_username");
        let order: Vec<&str> = merged
            .iter()
            .map(|row| str_of(row, "invitation_id"))
            .collect();
        // Text by its bytes: a capital first.
        assert_eq!(order, ["c", "b", "a", "a2"]);
    }

    // Against the test database. Each test makes users of its own, with
    // addresses of their own.

    /// A new user with an address on file, written in mixed case as people
    /// type it; answers the address folded, as invitations store it.
    async fn new_user_with_email(name: &str) -> (MaskedUser, String) {
        let user = new_user(name).await;
        let email = format!("{}@Example.com", user.username);
        user::TABLE
            .update(
                &json!(user.user_id),
                &obj(json!({ "email": email })),
                UpdateArgs::default(),
            )
            .await
            .unwrap()
            .unwrap();
        (user, email.to_lowercase())
    }

    async fn invite(from: &MaskedUser, to: &MaskedUser) -> String {
        let data = obj(json!({ "inviter_user_id": from.user_id, "invitee_user_id": to.user_id }));
        let row = INVITATIONS_TABLE
            .insert(&data, Some(&["invitation_id"]), false)
            .await
            .unwrap()
            .unwrap();
        str_of(&row, "invitation_id").to_string()
    }

    /// An invitation from `from` to `email` that lapses at `expires_at`.
    async fn invite_address(from: &MaskedUser, email: &str, expires_at: &str) -> String {
        let data = obj(
            json!({ "inviter_user_id": from.user_id, "invitee_email": email, "expires_at": expires_at }),
        );
        let row = EMAIL_INVITATIONS_TABLE
            .insert(&data, Some(&["invitation_id"]), false)
            .await
            .unwrap()
            .unwrap();
        str_of(&row, "invitation_id").to_string()
    }

    const OPEN_UNTIL: &str = "2099-12-31T00:00:00.000Z";
    const LAPSED: &str = "2020-01-01T00:00:00.000Z";

    /// The invitations in `table` whose `column` is the user's id.
    async fn invitation_ids(table: &Table, column: &str, user: &MaskedUser) -> Vec<String> {
        let rows = table
            .query(
                filters! { column => user.user_id.as_str() },
                SearchFilters::default(),
                None,
            )
            .await
            .unwrap();
        rows.iter()
            .map(|row| str_of(row, "invitation_id").to_string())
            .collect()
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    fn refused<T>(message: &str) -> SharingOutcome<T> {
        SharingOutcome::Refused(message.to_string())
    }

    #[test]
    fn a_users_sharing_group_is_the_others_then_the_user() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob]).await;
            assert_eq!(
                get_sharing_user_ids(&ann.user_id, None).await.unwrap(),
                [bob.user_id.clone(), ann.user_id.clone()]
            );
            assert_eq!(
                get_sharing_user_ids(&cy.user_id, None).await.unwrap(),
                std::slice::from_ref(&cy.user_id)
            );
            let error = get_sharing_user_ids("not-a-uuid", None).await.unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    #[test]
    fn the_sharing_page_lists_the_group_and_every_invitation_that_concerns_the_reader() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ((ann, ann_email), bob) = (new_user_with_email("ann").await, new_user("bob").await);
            let ((carol, carol_email), dave) =
                (new_user_with_email("carol").await, new_user("dave").await);
            share(&[&ann, &bob]).await;
            let stranger = format!("{}@example.com", unique_id("stranger"));
            let carol_to_ann = invite(&carol, &ann).await;
            let ann_to_carol = invite(&ann, &carol).await;
            let bob_to_dave = invite(&bob, &dave).await;
            let dave_to_carol = invite(&dave, &carol).await;
            let ann_to_carols_address = invite_address(&ann, &carol_email, OPEN_UNTIL).await;
            let bob_to_a_stranger = invite_address(&bob, &stranger, OPEN_UNTIL).await;
            let dave_to_anns_address = invite_address(&dave, &ann_email, OPEN_UNTIL).await;
            let carol_to_anns_address_lapsed = invite_address(&carol, &ann_email, LAPSED).await;

            let to_user = |id: &str, inviter: &MaskedUser, invitee: &MaskedUser| json!({ "invitation_id": id, "inviter": inviter.to_json(), "invitee": invitee.to_json() });
            let to_address = |id: &str, inviter: &MaskedUser, invitee: Json, expires_at: &str| json!({ "invitation_id": id, "inviter": inviter.to_json(), "invitee": invitee, "expires_at": expires_at });

            // Ann's group by name; then by invitee's name what was sent to
            // Ann and what her group sent; then by address what her group
            // sent, naming the address, and what is open at hers (Carol's
            // has lapsed).
            assert_eq!(
                get_sharing(&ann).await.unwrap(),
                json!({
                    "members": [ann.to_json(), bob.to_json()],
                    "invitations": [
                        to_user(&carol_to_ann, &carol, &ann),
                        to_user(&ann_to_carol, &ann, &carol),
                        to_user(&bob_to_dave, &bob, &dave),
                        to_address(&dave_to_anns_address, &dave, ann.to_json(), OPEN_UNTIL),
                        to_address(&ann_to_carols_address, &ann, json!({ "email": carol_email }), OPEN_UNTIL),
                        to_address(&bob_to_a_stranger, &bob, json!({ "email": stranger }), OPEN_UNTIL),
                    ],
                })
            );

            // Bob has no address and nothing was sent to him: what the group
            // sent, not what was sent to Ann.
            let bobs = get_sharing(&bob).await.unwrap();
            let ids: Vec<&str> = bobs["invitations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["invitation_id"].as_str().unwrap())
                .collect();
            assert_eq!(
                ids,
                [
                    &ann_to_carol,
                    &bob_to_dave,
                    &ann_to_carols_address,
                    &bob_to_a_stranger
                ]
            );

            // Carol shares with nobody: what she sent, lapsed too, and what
            // is open to her or her address. Two sent to her go by id.
            let mut sent_to_carol = [(ann_to_carol.clone(), &ann), (dave_to_carol.clone(), &dave)];
            sent_to_carol.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                get_sharing(&carol).await.unwrap(),
                json!({
                    "members": [],
                    "invitations": [
                        to_user(&carol_to_ann, &carol, &ann),
                        to_user(&sent_to_carol[0].0, sent_to_carol[0].1, &carol),
                        to_user(&sent_to_carol[1].0, sent_to_carol[1].1, &carol),
                        to_address(&carol_to_anns_address_lapsed, &carol, json!({ "email": ann_email }), LAPSED),
                        to_address(&ann_to_carols_address, &ann, carol.to_json(), OPEN_UNTIL),
                    ],
                })
            );
        })
    }

    #[test]
    fn a_row_is_acted_on_for_its_owner_by_anyone_in_their_group_while_it_is_live() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob]).await;
            let (live, gone) = (unique_id("acc"), unique_id("acc"));
            for (account_id, is_deleted) in [(&live, false), (&gone, true)] {
                let row = json!({ "account_id": account_id, "user_id": bob.user_id, "item_id": "item", "institution_id": "ins", "is_deleted": is_deleted });
                account::TABLE
                    .insert(&obj(row), None, false)
                    .await
                    .unwrap()
                    .unwrap();
            }
            assert_eq!(
                get_row_owner(&ann, &account::TABLE, &live).await.unwrap(),
                Some(bob.clone())
            );
            assert_eq!(
                get_row_owner(&bob, &account::TABLE, &live).await.unwrap(),
                Some(bob.clone())
            );
            assert_eq!(
                get_row_owner(&cy, &account::TABLE, &live).await.unwrap(),
                None
            );
            assert_eq!(
                get_row_owner(&ann, &account::TABLE, &gone).await.unwrap(),
                None
            );
            assert_eq!(
                get_row_owner(&ann, &account::TABLE, &unique_id("acc"))
                    .await
                    .unwrap(),
                None
            );
            let stranger = MaskedUser {
                user_id: "not-a-uuid".to_string(),
                username: "x".to_string(),
            };
            let error = get_row_owner(&stranger, &account::TABLE, &live)
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    #[test]
    fn an_invitation_is_declined_or_withdrawn_only_by_those_it_concerns() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ((ann, ann_email), bob) = (new_user_with_email("ann").await, new_user("bob").await);
            let ((carol, carol_email), dave) =
                (new_user_with_email("carol").await, new_user("dave").await);
            share(&[&ann, &bob]).await;
            let stranger = format!("{}@example.com", unique_id("stranger"));
            let carol_to_ann = invite(&carol, &ann).await;
            let ann_to_carol = invite(&ann, &carol).await;
            let ann_to_carols_address = invite_address(&ann, &carol_email, OPEN_UNTIL).await;
            let bob_to_a_stranger = invite_address(&bob, &stranger, OPEN_UNTIL).await;
            let carol_to_anns_address_lapsed = invite_address(&carol, &ann_email, LAPSED).await;
            let between = |users: &[&MaskedUser]| {
                Some(
                    users
                        .iter()
                        .map(|user| user.user_id.clone())
                        .collect::<Vec<_>>(),
                )
            };

            // Sent to Ann: only Ann may decline it, not Bob of her group.
            assert_eq!(
                delete_sharing_invitation(&dave, &carol_to_ann)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                delete_sharing_invitation(&bob, &carol_to_ann)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                delete_sharing_invitation(&ann, &carol_to_ann)
                    .await
                    .unwrap(),
                between(&[&carol, &ann])
            );
            assert_eq!(
                delete_sharing_invitation(&ann, &carol_to_ann)
                    .await
                    .unwrap(),
                None
            );
            // Sent by Ann: anyone in her group may withdraw it.
            assert_eq!(
                delete_sharing_invitation(&bob, &ann_to_carol)
                    .await
                    .unwrap(),
                between(&[&ann, &carol])
            );

            // To an address: whoever has it may decline it while it is open,
            // and is named; the group that sent it may withdraw it, lapsed or not.
            assert_eq!(
                delete_sharing_invitation(&dave, &ann_to_carols_address)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                delete_sharing_invitation(&carol, &ann_to_carols_address)
                    .await
                    .unwrap(),
                between(&[&ann, &carol])
            );
            assert_eq!(
                delete_sharing_invitation(&ann, &bob_to_a_stranger)
                    .await
                    .unwrap(),
                between(&[&bob])
            );
            assert_eq!(
                delete_sharing_invitation(&ann, &carol_to_anns_address_lapsed)
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(
                delete_sharing_invitation(&carol, &carol_to_anns_address_lapsed)
                    .await
                    .unwrap(),
                between(&[&carol, &ann])
            );
            assert!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &carol)
                    .await
                    .is_empty()
            );

            let error = delete_sharing_invitation(&ann, "not-a-uuid")
                .await
                .unwrap_err();
            assert_eq!(sqlstate(&error).as_deref(), Some("22P02"));
        })
    }

    #[test]
    fn accepting_an_invitation_joins_the_inviters_group_and_settles_every_invitation_between_its_members(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob) = (new_user("ann").await, new_user("bob").await);
            let ((carol, carol_email), dave) =
                (new_user_with_email("carol").await, new_user("dave").await);
            share(&[&ann, &bob]).await;
            let ann_to_carol = invite(&ann, &carol).await;
            invite(&carol, &bob).await;
            let dave_to_carol = invite(&dave, &carol).await;
            invite_address(&bob, &carol_email, OPEN_UNTIL).await;
            let dave_to_carols_address = invite_address(&dave, &carol_email, OPEN_UNTIL).await;

            // Not Dave's to accept, nor Ann's own; and one that doesn't exist.
            let closed = || refused("That invitation is no longer open.");
            assert_eq!(
                accept_sharing_invitation(&dave, &ann_to_carol)
                    .await
                    .unwrap(),
                closed()
            );
            assert_eq!(
                accept_sharing_invitation(&ann, &ann_to_carol)
                    .await
                    .unwrap(),
                closed()
            );
            assert_eq!(
                accept_sharing_invitation(&carol, &uuid::Uuid::new_v4().to_string())
                    .await
                    .unwrap(),
                closed()
            );

            // Carol joins Ann's group; the change reaches all three, Carol last.
            let SharingOutcome::Shared(group) = accept_sharing_invitation(&carol, &ann_to_carol)
                .await
                .unwrap()
            else {
                panic!("refused")
            };
            assert_eq!(group.last(), Some(&carol.user_id));
            assert_eq!(
                sorted(group),
                sorted(vec![
                    ann.user_id.clone(),
                    bob.user_id.clone(),
                    carol.user_id.clone()
                ])
            );
            assert_eq!(
                sorted(get_sharing_user_ids(&bob.user_id, None).await.unwrap()),
                sorted(get_sharing_user_ids(&carol.user_id, None).await.unwrap())
            );
            // Every invitation between two members is settled, to a user or
            // to an address; what Dave sent stays.
            assert!(invitation_ids(&INVITATIONS_TABLE, "inviter_user_id", &ann)
                .await
                .is_empty());
            assert!(
                invitation_ids(&INVITATIONS_TABLE, "inviter_user_id", &carol)
                    .await
                    .is_empty()
            );
            assert_eq!(
                invitation_ids(&INVITATIONS_TABLE, "inviter_user_id", &dave).await,
                std::slice::from_ref(&dave_to_carol)
            );
            assert!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &bob)
                    .await
                    .is_empty()
            );
            assert_eq!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &dave).await,
                [dave_to_carols_address]
            );

            // Someone in a group can't join another.
            assert_eq!(
                accept_sharing_invitation(&carol, &dave_to_carol)
                    .await
                    .unwrap(),
                refused("Stop sharing with your current group before joining another.")
            );

            // An invitation to an address, open and not one's own, makes a
            // new group when neither side has one.
            let ((erin, erin_email), frank) =
                (new_user_with_email("erin").await, new_user("frank").await);
            let to_erin = invite_address(&frank, &erin_email, OPEN_UNTIL).await;
            let lapsed = invite_address(&dave, &erin_email, LAPSED).await;
            assert_eq!(
                accept_sharing_invitation(&frank, &to_erin).await.unwrap(),
                closed()
            );
            assert_eq!(
                accept_sharing_invitation(&erin, &lapsed).await.unwrap(),
                closed()
            );
            assert_eq!(
                accept_sharing_invitation(&erin, &to_erin).await.unwrap(),
                SharingOutcome::Shared(vec![frank.user_id.clone(), erin.user_id.clone()])
            );
            assert!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &frank)
                    .await
                    .is_empty()
            );

            let demo = MaskedUser {
                user_id: dave.user_id.clone(),
                username: DEMO_USERNAME.to_string(),
            };
            assert_eq!(
                accept_sharing_invitation(&demo, &dave_to_carol)
                    .await
                    .unwrap(),
                refused(DEMO_REFUSAL)
            );
        })
    }

    #[test]
    fn removing_a_member_splits_the_group_and_deletes_the_pairs_that_span_the_split() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let (ann, bob, zed, cy) = (
                new_user("ann").await,
                new_user("bob").await,
                new_user("zed").await,
                new_user("cy").await,
            );
            share(&[&ann, &bob, &zed]).await;
            let txn = |owner: &MaskedUser| {
                let row = obj(
                    json!({ "transaction_id": unique_id("t"), "user_id": owner.user_id, "account_id": "acc", "date": "2026-03-05" }),
                );
                async move {
                    str_of(
                        &transaction::TABLE
                            .insert(&row, None, false)
                            .await
                            .unwrap()
                            .unwrap(),
                        "transaction_id",
                    )
                    .to_string()
                }
            };
            let long_ago = "2001-01-01T00:00:00.000Z";
            let pair = |owner: &MaskedUser, a: String, b: String, is_deleted: bool| {
                let pair_id = uuid::Uuid::new_v4().to_string();
                let row = obj(json!({
                    "pair_id": pair_id, "user_id": owner.user_id, "transaction_id_a": a, "transaction_id_b": b,
                    "status": "confirmed", "is_deleted": is_deleted, "updated": long_ago,
                }));
                async move {
                    transaction_pair::TABLE
                        .insert(&row, None, false)
                        .await
                        .unwrap()
                        .unwrap();
                    pair_id
                }
            };
            let anns = pair(&ann, txn(&ann).await, txn(&ann).await, false).await;
            let ann_and_bob = pair(&ann, txn(&ann).await, txn(&bob).await, false).await;
            let bob_and_zed = pair(&bob, txn(&bob).await, txn(&zed).await, false).await;
            let zed_and_ann = pair(&zed, txn(&zed).await, txn(&ann).await, false).await;
            let zeds = pair(&zed, txn(&zed).await, txn(&zed).await, false).await;
            let deleted_before = pair(&ann, txn(&ann).await, txn(&zed).await, true).await;
            // (deleted, stamped since it was written)
            let pair_state = |pair_id: String| async move {
                let options = SearchFilters {
                    exclude_deleted: Some(false),
                    ..Default::default()
                };
                let rows = transaction_pair::TABLE
                    .query(filters! { "pair_id" => pair_id }, options, None)
                    .await
                    .unwrap();
                (
                    rows[0]["is_deleted"] == json!(true),
                    rows[0]["updated"] != json!(long_ago),
                )
            };

            // Only someone in one's own group.
            let not_shared = || refused("You don't share data with that user.");
            assert_eq!(
                remove_sharing_member(&cy, &zed.user_id).await.unwrap(),
                not_shared()
            );
            assert_eq!(
                remove_sharing_member(&ann, &cy.user_id).await.unwrap(),
                not_shared()
            );

            // Zed leaves: the change reaches everyone who was in the group.
            let SharingOutcome::Shared(former) =
                remove_sharing_member(&ann, &zed.user_id).await.unwrap()
            else {
                panic!("refused")
            };
            assert_eq!(former.last(), Some(&ann.user_id));
            assert_eq!(
                sorted(former),
                sorted(vec![
                    ann.user_id.clone(),
                    bob.user_id.clone(),
                    zed.user_id.clone()
                ])
            );
            assert_eq!(
                get_sharing_user_ids(&zed.user_id, None).await.unwrap(),
                std::slice::from_ref(&zed.user_id)
            );
            assert_eq!(
                get_sharing_user_ids(&ann.user_id, None).await.unwrap(),
                [bob.user_id.clone(), ann.user_id.clone()]
            );
            // The live pairs with exactly one half Zed's are deleted.
            assert_eq!(pair_state(anns.clone()).await, (false, false));
            assert_eq!(pair_state(ann_and_bob.clone()).await, (false, false));
            assert_eq!(pair_state(bob_and_zed).await, (true, true));
            assert_eq!(pair_state(zed_and_ann).await, (true, true));
            assert_eq!(pair_state(zeds).await, (false, false));
            assert_eq!(pair_state(deleted_before).await, (true, false));

            // A group left with one member is dissolved.
            assert!(matches!(
                remove_sharing_member(&bob, &ann.user_id).await.unwrap(),
                SharingOutcome::Shared(_)
            ));
            assert_eq!(
                get_sharing_user_ids(&bob.user_id, None).await.unwrap(),
                std::slice::from_ref(&bob.user_id)
            );
            assert_eq!(
                get_sharing_user_ids(&ann.user_id, None).await.unwrap(),
                std::slice::from_ref(&ann.user_id)
            );
            assert_eq!(pair_state(ann_and_bob).await, (true, true));
            assert_eq!(pair_state(anns).await, (false, false));
        })
    }

    // "inviteByEmail" and "inviteToShare"

    async fn sent_by_email(user: &MaskedUser, email: &str) -> EmailInvitationSent {
        match invite_by_email(user, email).await.unwrap() {
            SharingOutcome::Shared(sent) => sent,
            SharingOutcome::Refused(message) => panic!("refused: {message}"),
        }
    }

    fn expires_at(sent: &EmailInvitationSent) -> String {
        sent.invitation
            .expires_at
            .as_ref()
            .and_then(Json::as_str)
            .unwrap()
            .to_string()
    }

    #[test]
    fn an_address_gets_an_invitation_open_for_thirty_days_answered_alike_whether_anyone_has_the_address(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            assert_eq!(EMAIL_INVITATION_LIFETIME_MS, 2_592_000_000.0);
            let (ann, (carol, carol_email)) =
                (new_user("ann").await, new_user_with_email("carol").await);
            let nobodys = format!("{}@example.com", unique_id("friend"));

            let before = JsDate::now_ms();
            let to_nobody = sent_by_email(&ann, &format!("  {}  ", nobodys.to_uppercase())).await;
            let after = JsDate::now_ms();
            let lapses = JsDate::parse(&expires_at(&to_nobody)).get_time();
            assert!(
                before + EMAIL_INVITATION_LIFETIME_MS <= lapses
                    && lapses <= after + EMAIL_INVITATION_LIFETIME_MS
            );
            assert_eq!(to_nobody.invitee_user_id, None);
            assert_eq!(to_nobody.invitation.inviter, ann);
            // The address is stored trimmed and folded, and what the
            // invitation answers is the row the database kept.
            assert_eq!(to_nobody.invitation.invitee, SharingInvitee::Email(nobodys));
            let stored = EMAIL_INVITATIONS_TABLE
                .query(
                    filters! { "inviter_user_id" => ann.user_id.as_str() },
                    SearchFilters::default(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(stored.len(), 1);
            assert_eq!(
                str_of(&stored[0], "invitation_id"),
                to_nobody.invitation.invitation_id
            );
            assert_eq!(
                Some(value_of(&stored[0], "expires_at")),
                to_nobody.invitation.expires_at
            );

            // Carol has her address: the same answer; only the event learns who.
            let to_carol = sent_by_email(&ann, &carol_email).await;
            assert_eq!(to_carol.invitee_user_id, Some(carol.user_id.clone()));
            assert_eq!(
                to_carol.invitation.invitee,
                SharingInvitee::Email(carol_email)
            );
            assert_eq!(to_carol.invitation.inviter, ann);
            assert!(to_carol.invitation.expires_at.is_some());
        })
    }

    #[test]
    fn a_user_keeps_twenty_invitations_to_addresses_and_may_renew_any_of_them() {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            assert_eq!(EMAIL_INVITATIONS_PER_USER, 20);
            let ann = new_user("ann").await;
            let address = |n: usize| format!("friend{n}-{}@example.com", ann.username);
            let first = sent_by_email(&ann, &address(0)).await;
            // Inviting an address again keeps the invitation and restarts its time.
            let again = sent_by_email(&ann, &address(0)).await;
            assert_eq!(
                again.invitation.invitation_id,
                first.invitation.invitation_id
            );
            assert!(
                JsDate::parse(&expires_at(&again)).get_time()
                    >= JsDate::parse(&expires_at(&first)).get_time()
            );

            for n in 1..EMAIL_INVITATIONS_PER_USER {
                sent_by_email(&ann, &address(n)).await;
            }
            assert_eq!(
                invite_by_email(&ann, &address(99)).await.unwrap(),
                refused("You have 20 invitations sent to email addresses. Withdraw one before sending another.")
            );
            assert_eq!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &ann)
                    .await
                    .len(),
                EMAIL_INVITATIONS_PER_USER
            );
            // At the cap, renewing one is allowed: it adds no row.
            assert_eq!(sent_by_email(&ann, &address(5)).await.invitee_user_id, None);
            assert_eq!(
                invitation_ids(&EMAIL_INVITATIONS_TABLE, "inviter_user_id", &ann)
                    .await
                    .len(),
                EMAIL_INVITATIONS_PER_USER
            );
        })
    }

    #[test]
    fn nobody_invites_themself_or_someone_they_share_with_and_inviting_twice_answers_the_open_invitation(
    ) {
        test_database::run(async {
            if !test_database::ready().await {
                return;
            }
            let ((ann, ann_email), (bob, bob_email)) = (
                new_user_with_email("ann").await,
                new_user_with_email("bob").await,
            );
            let carol = new_user("carol").await;
            share(&[&ann, &bob]).await;
            let already = format!("You already share data with {}.", bob.username);
            assert_eq!(
                invite_by_email(&ann, &ann_email).await.unwrap(),
                refused("You can't invite yourself.")
            );
            assert_eq!(
                invite_by_email(&ann, &bob_email).await.unwrap(),
                refused(&already)
            );
            assert_eq!(
                invite_to_share(&ann, &ann.username).await.unwrap(),
                refused("You can't invite yourself.")
            );
            assert_eq!(
                invite_to_share(&ann, &bob.username).await.unwrap(),
                refused(&already)
            );
            assert_eq!(
                invite_to_share(&ann, &unique_id("nobody")).await.unwrap(),
                refused("No user has that username.")
            );

            let SharingOutcome::Shared(sent) =
                invite_to_share(&ann, &carol.username).await.unwrap()
            else {
                panic!("refused")
            };
            assert_eq!(
                (&sent.inviter, &sent.invitee),
                (&ann, &SharingInvitee::User(carol.clone()))
            );
            let SharingOutcome::Shared(again) =
                invite_to_share(&ann, &carol.username).await.unwrap()
            else {
                panic!("refused")
            };
            assert_eq!(again.invitation_id, sent.invitation_id);
            // The one invited is told to accept rather than invite back.
            assert_eq!(
                invite_to_share(&carol, &ann.username).await.unwrap(),
                refused(&format!(
                    "{} already invited you. Accept that invitation.",
                    ann.username
                ))
            );
        })
    }
}
