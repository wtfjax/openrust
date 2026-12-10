//! Account-backed members and invitations for this computer's registered host.

use super::{
    ACCOUNT_REQUIRED, Account, Failure, OperationFailure, read_response, service_origin,
    stored_session, user_id,
};
use crate::ob::iso;
use crate::store::Store;
use crate::team_host::{DirectoryHost, registered_directory_host};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

const INVALID_RESPONSE: &str = "The account service returned invalid team data.";
const NOT_REGISTERED: &str = "Register this computer as a team server first.";
const MEMBER_NOT_FOUND: &str = "Team member not found.";
const INVITE_NOT_FOUND: &str = "Team invitation not found.";
const DATE_LIMIT: i64 = 8_640_000_000_000_000;

enum Channel {
    ListMembers,
    UpdateMember,
    RemoveMember,
    ListInvites,
    CreateInvite,
    RevokeInvite,
}

impl Channel {
    fn from_ipc(channel: &str) -> Option<Self> {
        Some(match channel {
            "host:list-members" => Self::ListMembers,
            // coverage-partial: host:update-member — altera o diretório e as sessões na conta; auditoria e permissões locais de membros dependem do host de equipe.
            "host:update-member" => Self::UpdateMember,
            // coverage-partial: host:remove-member — revoga membro e sessões na conta; limpeza das preferências e permissões locais depende do host de equipe.
            "host:remove-member" => Self::RemoveMember,
            "host:list-invites" => Self::ListInvites,
            "host:create-invite" => Self::CreateInvite,
            "host:revoke-invite" => Self::RevokeInvite,
            _ => return None,
        })
    }

    fn is_list(&self) -> bool {
        matches!(self, Self::ListMembers | Self::ListInvites)
    }
}

pub(crate) fn handles(channel: &str) -> bool {
    Channel::from_ipc(channel).is_some()
}

pub(crate) fn handle(
    store: &Store,
    account: Option<&Account>,
    channel: &str,
    input: &Value,
) -> Option<Result<Value, String>> {
    let channel = Channel::from_ipc(channel)?;
    Some((|| {
        let Some(account) = account else {
            return if channel.is_list() {
                Ok(json!([]))
            } else {
                Err(ACCOUNT_REQUIRED.into())
            };
        };
        if channel.is_list() && stored_session(store)?.is_none() {
            return Ok(json!([]));
        }
        account.with_session(store, |bearer, user| {
            let host = registered_directory_host(&store.db(), user_id(user)?)?;
            let Some(host) = host else {
                return if channel.is_list() {
                    Ok(json!([]))
                } else {
                    Err(NOT_REGISTERED.into())
                };
            };
            let directory = Directory {
                account,
                bearer,
                host,
            };
            match channel {
                Channel::ListMembers => directory.members(true).map(Value::Array),
                Channel::UpdateMember => directory.update_member(input),
                Channel::RemoveMember => directory.remove_member(required_id(input, "memberId")?),
                Channel::ListInvites => directory.list_invites(),
                Channel::CreateInvite => directory.create_invite(input),
                Channel::RevokeInvite => directory.revoke_invite(required_id(input, "inviteId")?),
            }
        })
    })())
}

enum Request<'a> {
    Get,
    Post(&'a Value),
    Patch(&'a Value),
    Delete,
}

struct Directory<'a> {
    account: &'a Account,
    bearer: &'a str,
    host: DirectoryHost,
}

impl Directory<'_> {
    fn request(&self, path: &str, method: Request<'_>) -> Result<Value, String> {
        let url = self.account.base.join(path).map_err(|_| INVALID_RESPONSE)?;
        let bearer = format!("Bearer {}", self.bearer);
        let http = &self.account.http;
        let response = match method {
            Request::Get => http
                .get(url.as_str())
                .header("authorization", bearer)
                .call(),
            Request::Delete => http
                .delete(url.as_str())
                .header("authorization", bearer)
                .call(),
            Request::Post(body) | Request::Patch(body) => {
                let request = if matches!(method, Request::Post(_)) {
                    http.post(url.as_str())
                } else {
                    http.patch(url.as_str())
                };
                request
                    .header("authorization", bearer)
                    .header("content-type", "application/json")
                    .send(body.to_string())
            }
        };
        response
            .map_err(|_| Failure::Unavailable)
            .and_then(|response| read_response(response, 1024 * 1024, false))
            .map_err(|failure| OperationFailure::Request(failure).message())
    }

    fn change(&self, path: &str, method: Request<'_>) -> Result<Value, String> {
        let response = self.request(path, method)?;
        if !response.is_null() {
            return Err(INVALID_RESPONSE.into());
        }
        Ok(Value::Null)
    }

    fn members(&self, chat_colors: bool) -> Result<Vec<Value>, String> {
        let path = format!("/v2/remote/hosts/{}/members/", self.host.id);
        let response = self.request(&path, Request::Get)?;
        rows(&response, "members")?
            .iter()
            .map(|row| {
                decode_member(row, &self.account.base, chat_colors).ok_or(INVALID_RESPONSE.into())
            })
            .collect()
    }

    fn member_path(&self, member_id: &str) -> String {
        format!("/v2/remote/hosts/{}/members/{member_id}", self.host.id)
    }

    fn remove_member(&self, member_id: &str) -> Result<Value, String> {
        self.change(&self.member_path(member_id), Request::Delete)
    }

    fn update_member(&self, input: &Value) -> Result<Value, String> {
        let id = required_id(&input["memberId"], "memberId")?;
        let role = input
            .get("role")
            .map(|role| team_role(role).ok_or("Invalid team member role."))
            .transpose()?;
        let disabled = input
            .get("disabled")
            .map(|state| state.as_bool().ok_or("Invalid team member state."))
            .transpose()?;
        let current = self
            .members(false)?
            .into_iter()
            .find(|member| member["id"] == id && member["role"] != "owner")
            .ok_or(MEMBER_NOT_FOUND)?;
        if disabled == Some(true) {
            self.remove_member(id)?;
        } else {
            let mut update = json!({ "role": role.or_else(|| current["role"].as_str()) });
            if disabled == Some(false) {
                update["reactivate"] = json!(true);
            }
            self.change(&self.member_path(id), Request::Patch(&update))?;
        }
        self.members(false)?
            .into_iter()
            .find(|member| member["id"] == id)
            .ok_or_else(|| MEMBER_NOT_FOUND.into())
    }

    fn invites_path(&self) -> String {
        format!("/v2/remote/hosts/{}/invites", self.host.id)
    }

    fn invite_rows(&self) -> Result<Vec<Invite>, String> {
        let response = self.request(&self.invites_path(), Request::Get)?;
        rows(&response, "invites")?
            .iter()
            .map(|row| Invite::decode(row).ok_or(INVALID_RESPONSE.into()))
            .collect()
    }

    fn list_invites(&self) -> Result<Value, String> {
        Ok(Value::Array(
            self.invite_rows()?
                .into_iter()
                .filter(|invite| !invite.revoked)
                .map(|invite| invite.summary)
                .collect(),
        ))
    }

    fn revoke_invite(&self, id: &str) -> Result<Value, String> {
        // The service's delete route takes only the invite ID. Bind it to this host first.
        let invites = self.invite_rows()?;
        if !invites.iter().any(|invite| invite.summary["id"] == id) {
            return Err(INVITE_NOT_FOUND.into());
        }
        self.delete_known_invite(id)
    }

    fn delete_known_invite(&self, id: &str) -> Result<Value, String> {
        self.change(&format!("/v2/remote/invites/{id}"), Request::Delete)
    }

    fn create_invite(&self, input: &Value) -> Result<Value, String> {
        let role = team_role(&input["role"]).ok_or("Unknown team role.")?;
        let email = input
            .get("email")
            .map(|value| limited(value, 254).ok_or("Invalid invitation email."))
            .transpose()?
            .map(crate::js::trim)
            .filter(|email| !email.is_empty());
        let permanent = input
            .get("permanent")
            .map(|value| value.as_bool().ok_or("Invalid permanent invitation flag."))
            .transpose()?;
        let mut create = json!({ "role": role });
        if let Some(email) = email {
            create["email"] = json!(email);
        }
        if permanent == Some(true) {
            create["permanent"] = json!(true);
        }
        let response = self.request(&self.invites_path(), Request::Post(&create))?;
        let id = identifier(&response["inviteId"]).ok_or(INVALID_RESPONSE)?;
        let result = self.finish_invite(&response, id, role, email);
        if result.is_err() && self.delete_known_invite(id).is_err() {
            return Err("The invitation could not be completed or revoked. Refresh the invitation list before trying again.".into());
        }
        result
    }

    fn finish_invite(
        &self,
        response: &Value,
        id: &str,
        role: &str,
        email: Option<&str>,
    ) -> Result<Value, String> {
        let expires = date_millis(&response["expiresAt"]).ok_or(INVALID_RESPONSE)?;
        let token = response["token"]
            .as_str()
            .filter(|token| {
                (32..=64).contains(&token.len())
                    && token
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
            .ok_or(INVALID_RESPONSE)?;
        let fingerprint = URL_SAFE_NO_PAD.encode(Sha256::digest(self.host.public_key.as_bytes()));
        let mut link = Url::parse("https://openbot.run/join").expect("valid invitation origin");
        link.query_pairs_mut()
            .append_pair("api", service_origin().as_str().trim_end_matches('/'))
            .append_pair("server", &self.host.id.to_string())
            .append_pair("fingerprint", &fingerprint)
            .append_pair("invite", token);
        let link = link.as_str();
        if let Some(email) = email {
            let payload = json!({
                "email": email, "serverName": self.host.name, "inviteUrl": link, "role": role,
            });
            self.change("/v1/team-invitations/email", Request::Post(&payload))?;
        }
        Ok(json!({
            "id": id, "role": role, "email": email, "inviteUrl": link, "usedAt": null,
            "expiresAt": js_date(expires), "permanent": is_permanent(response, expires),
            "useCount": use_count(response),
        }))
    }
}

struct Invite {
    summary: Value,
    revoked: bool,
}

impl Invite {
    fn decode(row: &Value) -> Option<Self> {
        let expires = date_millis(&row["expiresAt"])?;
        let revoked = nullable(row, "revokedAt", date_millis)?.is_some();
        let summary = json!({
            "id": identifier(&row["inviteId"])?,
            "role": team_role(&row["role"])?,
            "email": nullable(row, "email", |value| limited(value, 254))?,
            "expiresAt": js_date(expires),
            "usedAt": nullable(row, "usedAt", date_millis)?.map(js_date),
            "permanent": is_permanent(row, expires), "useCount": use_count(row),
        });
        Some(Self { summary, revoked })
    }
}

fn decode_member(row: &Value, base: &Url, chat_colors: bool) -> Option<Value> {
    let email = limited(&row["email"], 254).filter(|email| !email.is_empty())?;
    let role = row["role"]
        .as_str()
        .filter(|role| matches!(*role, "owner" | "admin" | "member"))?;
    let state = row["status"]
        .as_str()
        .filter(|state| matches!(*state, "active" | "revoked"))?;
    let avatar = nullable(row, "avatarUrl", |value| limited(value, 2048))?
        .filter(|avatar| !avatar.is_empty())
        .and_then(|avatar| base.join(avatar).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        });
    let mut member = json!({
        "id": identifier(&row["membershipId"])?,
        "username": email, "email": email, "role": role, "disabled": state == "revoked",
        "name": nullable(row, "name", |value| limited(value, 120))?,
        "avatarUrl": avatar.map(|url| url.to_string()),
        "createdAt": js_date(date_millis(&row["createdAt"])?),
    });
    if chat_colors
        && let Some(color) = row["chatColor"].as_str().filter(|color| {
            color.len() == 7
                && color.starts_with('#')
                && color.as_bytes()[1..]
                    .iter()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    {
        member["chatColor"] = json!(color);
    }
    Some(member)
}

fn rows<'a>(response: &'a Value, field: &str) -> Result<&'a [Value], String> {
    response[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| INVALID_RESPONSE.into())
}

fn limited(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|text| crate::js::len(text) <= limit)
}

fn identifier(value: &Value) -> Option<&str> {
    limited(value, 128).filter(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
    })
}

fn required_id<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    identifier(value).ok_or_else(|| format!("{field} is invalid."))
}

fn team_role(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|role| matches!(*role, "admin" | "member"))
}

fn nullable<'a, T>(
    row: &'a Value,
    field: &str,
    decode: impl FnOnce(&'a Value) -> Option<T>,
) -> Option<Option<T>> {
    let value = row.get(field)?;
    if value.is_null() {
        Some(None)
    } else {
        decode(value).map(Some)
    }
}

fn date_millis(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .filter(|date| (0..=DATE_LIMIT).contains(date))
}

fn js_date(epoch: i64) -> String {
    let date = iso(epoch);
    if date.len() != 24
        && let Some((year, suffix)) = date.split_once('-')
    {
        return format!("+{year:0>6}-{suffix}");
    }
    date
}

fn is_permanent(response: &Value, expires: i64) -> bool {
    response["permanent"] == true || expires == DATE_LIMIT
}

fn use_count(response: &Value) -> u64 {
    response["useCount"]
        .as_u64()
        .filter(|count| *count <= 9_007_199_254_740_991)
        .unwrap_or(0)
}
