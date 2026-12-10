use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) const TEXT_LIMIT: usize = 512;
pub(crate) const NOTES_LIMIT: usize = 4096;
pub(crate) const PASSWORD_LIMIT: usize = 1024;
const AGENT_LIMIT: usize = 1000;
const MISSING: &str = "The Vault item no longer exists.";
const INVALID: &str = "Invalid Vault item.";

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub logins: Vec<Login>,
    cards: Vec<Card>,
    contacts: Vec<Contact>,
    #[serde(default)]
    api_keys: Vec<ApiKey>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Item {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    added_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agents: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Login {
    #[serde(flatten)]
    pub item: Item,
    pub website: String,
    pub username: String,
    pub password: String,
    pub notes: String,
    pub two_step_key: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    #[serde(flatten)]
    item: Item,
    label: String,
    name_on_card: String,
    number: String,
    exp_month: u64,
    exp_year: u64,
    security_code: String,
    billing_contact_id: Option<String>,
    #[serde(default)]
    fill_sites: Vec<FillSite>,
}

#[derive(Clone, Serialize, Deserialize)]
struct FillSite {
    page: String,
    frames: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contact {
    #[serde(flatten)]
    item: Item,
    label: String,
    full_name: String,
    address: String,
    address2: String,
    city: String,
    region: String,
    postal_code: String,
    country: String,
    phone: String,
    email: String,
}

#[derive(Serialize, Deserialize)]
struct ApiKey {
    #[serde(flatten)]
    item: Item,
    name: String,
    notes: String,
    key: String,
}

pub(super) fn id(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && crate::js::len(id) <= 64)
        .ok_or(INVALID)
}

fn optional_id(value: &Value) -> Result<Option<&str>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    id(value).map(Some)
}

fn raw(value: &Value, limit: usize) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|text| crate::js::len(text) <= limit)
        .ok_or("A Vault field is invalid or too long.")
}

fn trimmed(value: &Value, limit: usize) -> Result<String, &'static str> {
    Ok(raw(value, limit)?.trim().to_owned())
}

fn replacement<'a>(
    input: &'a Value,
    previous: Option<&'a str>,
    limit: usize,
) -> Result<Option<&'a str>, &'static str> {
    if input.is_null() {
        return Ok(previous);
    }
    raw(input, limit).map(Some)
}

fn scope(value: Option<&Value>) -> Result<Option<Option<Vec<String>>>, &'static str> {
    let Some(value) = value else { return Ok(None) };
    if value.is_null() {
        return Ok(Some(None));
    }
    let agents = value
        .as_array()
        .filter(|agents| !agents.is_empty() && agents.len() <= AGENT_LIMIT)
        .ok_or("Select at least one agent for the Vault item.")?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for agent in agents {
        let agent = raw(agent, 128)?;
        if agent.is_empty() {
            return Err(INVALID);
        }
        if seen.insert(agent) {
            ids.push(agent.into());
        }
    }
    Ok(Some(Some(ids)))
}

impl Item {
    pub(super) fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            added_by: None,
            agents: None,
        }
    }

    fn edited(previous: Option<&Self>, agents: Option<Option<Vec<String>>>) -> Self {
        let mut item = previous.cloned().unwrap_or_else(Self::new);
        if let Some(agents) = agents {
            item.agents = agents;
        }
        item
    }

    fn summary(&self, fields: Value) -> Value {
        let mut fields = fields.as_object().expect("Vault summary fields").clone();
        fields.insert("id".into(), json!(self.id));
        if let Some(added_by) = &self.added_by {
            fields.insert("addedBy".into(), json!(added_by));
        }
        if let Some(agents) = &self.agents {
            fields.insert("agents".into(), json!(agents));
        }
        Value::Object(fields)
    }
}

pub(super) fn website(value: &str) -> Option<url::Url> {
    let value = value.trim();
    let explicit = value.split_once("://").is_some_and(|(scheme, _)| {
        scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+.-".contains(&byte))
    });
    let url = if explicit {
        url::Url::parse(value)
    } else {
        url::Url::parse(&format!("https://{value}"))
    }
    .ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn same_site(saved: &str, url: &url::Url, exact_hostname: bool) -> bool {
    let Some(saved) = website(saved) else {
        return false;
    };
    if saved.scheme() != url.scheme() {
        return false;
    }
    if exact_hostname {
        saved.host_str() == url.host_str()
    } else {
        let strip_www = |url: &url::Url| {
            let host = url.host_str().unwrap_or_default();
            host.strip_prefix("www.").unwrap_or(host).to_owned()
        };
        saved.port() == url.port() && strip_www(&saved) == strip_www(url)
    }
}

fn valid_card_number(input: &str) -> Option<String> {
    let digits: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if !(12..=19).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(index, byte)| {
            let digit = u32::from(byte - b'0');
            if index % 2 == 0 {
                digit
            } else {
                let doubled = digit * 2;
                if doubled > 9 { doubled - 9 } else { doubled }
            }
        })
        .sum();
    (sum % 10 == 0).then_some(digits)
}

fn card_brand(number: &str) -> Option<&'static str> {
    let prefix = |width| {
        number
            .get(..width)
            .and_then(|n| n.parse::<u16>().ok())
            .unwrap_or(0)
    };
    if number.starts_with('4') {
        Some("visa")
    } else if (51..=55).contains(&prefix(2))
        || (222..=272).contains(&prefix(3)) && prefix(4) <= 2720
    {
        Some("mastercard")
    } else if matches!(prefix(2), 34 | 37) {
        Some("amex")
    } else if prefix(4) == 6011 || prefix(2) == 65 || (644..=649).contains(&prefix(3)) {
        Some("discover")
    } else {
        None
    }
}

fn position<T>(
    items: &[T],
    requested: Option<&str>,
    item: impl Fn(&T) -> &Item,
) -> Result<Option<usize>, &'static str> {
    requested
        .map(|id| {
            items
                .iter()
                .position(|row| item(row).id == id)
                .ok_or(MISSING)
        })
        .transpose()
}

fn put<T>(items: &mut Vec<T>, index: Option<usize>, item: T) {
    if let Some(index) = index {
        items[index] = item
    } else {
        items.push(item)
    }
}

impl Record {
    pub(super) fn state(&self) -> Value {
        let logins = self.logins.iter().map(|login| login.item.summary(json!({
            "kind": "login", "website": login.website, "username": login.username, "notes": login.notes,
            "hasPassword": !login.password.is_empty(), "hasTwoStep": login.two_step_key.is_some(),
        })));
        let cards = self.cards.iter().map(|card| {
            let last4 = card
                .number
                .get(card.number.len().saturating_sub(4)..)
                .unwrap_or_default();
            let fill_sites: Vec<_> = card.fill_sites.iter().map(|site| &site.page).collect();
            card.item.summary(json!({
                "kind": "card", "label": card.label, "nameOnCard": card.name_on_card,
                "brand": card_brand(&card.number), "last4": last4,
                "expMonth": card.exp_month, "expYear": card.exp_year,
                "billingContactId": card.billing_contact_id, "fillSites": fill_sites,
            }))
        });
        let contacts = self.contacts.iter().map(|contact| {
            contact.item.summary(json!({
            "kind": "contact", "label": contact.label, "fullName": contact.full_name,
            "address": contact.address, "address2": contact.address2, "city": contact.city,
            "region": contact.region, "postalCode": contact.postal_code, "country": contact.country,
            "phone": contact.phone, "email": contact.email,
        }))
        });
        let api_keys = self.api_keys.iter().map(|key| {
            key.item.summary(json!({
            "kind": "apiKey", "name": key.name, "notes": key.notes, "hasKey": !key.key.is_empty(),
        }))
        });
        let items: Vec<_> = logins
            .chain(cards)
            .chain(contacts)
            .chain(api_keys)
            .collect();
        json!({ "status": "ready", "agentScope": true, "items": items })
    }

    pub(super) fn save(&mut self, input: &Value) -> Result<(), &'static str> {
        let requested = optional_id(input.get("id").ok_or(INVALID)?)?;
        let agents = scope(input.get("agents"))?;
        match input["kind"].as_str() {
            Some("login") => self.save_login(input, requested, agents),
            Some("card") => self.save_card(input, requested, agents),
            Some("contact") => self.save_contact(input, requested, agents),
            Some("apiKey") => self.save_api_key(input, requested, agents),
            _ => Err(INVALID),
        }
    }

    fn save_login(
        &mut self,
        input: &Value,
        requested: Option<&str>,
        agents: Option<Option<Vec<String>>>,
    ) -> Result<(), &'static str> {
        let address = trimmed(&input["website"], TEXT_LIMIT)?;
        let url = website(&address).ok_or("Enter a valid website.")?;
        let username = trimmed(&input["username"], TEXT_LIMIT)?;
        let notes = trimmed(&input["notes"], NOTES_LIMIT)?;
        let two_step_key = input
            .get("twoStepKey")
            .map(|key| {
                let text = raw(key, super::totp::KEY_LIMIT)?.trim();
                if text.is_empty() {
                    Ok(None)
                } else {
                    super::totp::normalize(text)
                        .map(Some)
                        .ok_or("Invalid two-step key.")
                }
            })
            .transpose()?;
        let index = position(&self.logins, requested, |login| &login.item)?;
        let previous = index.map(|index| &self.logins[index]);
        let password = replacement(
            input.get("password").ok_or(INVALID)?,
            previous.map(|login| login.password.as_str()),
            PASSWORD_LIMIT,
        )?
        .filter(|password| !password.trim().is_empty())
        .ok_or("A password is required.")?
        .to_owned();
        if requested.is_none() {
            let mut matched = false;
            for login in self.logins.iter_mut().filter(|login| {
                login.username == username && same_site(&login.website, &url, false)
            }) {
                login.password.clone_from(&password);
                if !notes.is_empty() {
                    login.notes.clone_from(&notes);
                }
                if let Some(key) = &two_step_key {
                    login.two_step_key.clone_from(key);
                }
                if !matched
                    && let Some(Some(new_agents)) = &agents
                    && let Some(old_agents) = &mut login.item.agents
                {
                    let mut combined = new_agents.clone();
                    for id in old_agents.iter() {
                        if combined.len() >= AGENT_LIMIT {
                            break;
                        }
                        if !combined.contains(id) {
                            combined.push(id.clone());
                        }
                    }
                    *old_agents = combined;
                }
                matched = true;
            }
            if matched {
                return Ok(());
            }
        }
        let previous = index.map(|index| &self.logins[index]);
        let login = Login {
            item: Item::edited(previous.map(|login| &login.item), agents),
            website: address,
            username,
            password,
            notes,
            two_step_key: two_step_key
                .unwrap_or_else(|| previous.and_then(|login| login.two_step_key.clone())),
        };
        put(&mut self.logins, index, login);
        Ok(())
    }

    fn save_card(
        &mut self,
        input: &Value,
        requested: Option<&str>,
        agents: Option<Option<Vec<String>>>,
    ) -> Result<(), &'static str> {
        let index = position(&self.cards, requested, |card| &card.item)?;
        let previous = index.map(|index| &self.cards[index]);
        let number = replacement(
            input.get("number").ok_or(INVALID)?,
            previous.map(|card| card.number.as_str()),
            32,
        )?
        .and_then(valid_card_number)
        .ok_or("Enter a valid card number.")?;
        let code = replacement(
            input.get("securityCode").ok_or(INVALID)?,
            previous.map(|card| card.security_code.as_str()),
            8,
        )?
        .unwrap_or_default()
        .trim();
        if !code.is_empty()
            && (!(3..=4).contains(&code.len()) || !code.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err("Enter a valid card security code.");
        }
        let contact = optional_id(input.get("billingContactId").ok_or(INVALID)?)?;
        position(&self.contacts, contact, |contact| &contact.item)?;
        let kept = input
            .get("fillSites")
            .map(|sites| {
                let sites = sites
                    .as_array()
                    .filter(|sites| sites.len() <= 100)
                    .ok_or(INVALID)?;
                sites
                    .iter()
                    .map(|site| raw(site, TEXT_LIMIT))
                    .collect::<Result<HashSet<_>, _>>()
            })
            .transpose()?;
        let exp_month = input["expMonth"]
            .as_u64()
            .filter(|month| (1..=12).contains(month))
            .ok_or(INVALID)?;
        let exp_year = input["expYear"]
            .as_u64()
            .filter(|year| (2000..=2099).contains(year))
            .ok_or(INVALID)?;
        let fill_sites = previous
            .into_iter()
            .flat_map(|card| &card.fill_sites)
            .filter(|site| {
                kept.as_ref()
                    .is_none_or(|kept| kept.contains(site.page.as_str()))
            })
            .cloned()
            .collect();
        let card = Card {
            item: Item::edited(previous.map(|card| &card.item), agents),
            label: trimmed(&input["label"], TEXT_LIMIT)?,
            name_on_card: trimmed(&input["nameOnCard"], TEXT_LIMIT)?,
            number,
            exp_month,
            exp_year,
            security_code: code.to_owned(),
            billing_contact_id: contact.map(str::to_owned),
            fill_sites,
        };
        put(&mut self.cards, index, card);
        Ok(())
    }

    fn save_contact(
        &mut self,
        input: &Value,
        requested: Option<&str>,
        agents: Option<Option<Vec<String>>>,
    ) -> Result<(), &'static str> {
        let index = position(&self.contacts, requested, |contact| &contact.item)?;
        let field = |name: &str| trimmed(&input[name], TEXT_LIMIT);
        let country = field("country")?.to_uppercase();
        if !country.is_empty()
            && (country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_uppercase()))
        {
            return Err(INVALID);
        }
        let contact = Contact {
            item: Item::edited(index.map(|index| &self.contacts[index].item), agents),
            label: field("label")?,
            full_name: field("fullName")?,
            address: field("address")?,
            address2: field("address2")?,
            city: field("city")?,
            region: field("region")?,
            postal_code: field("postalCode")?,
            country,
            phone: field("phone")?,
            email: field("email")?,
        };
        if [
            &contact.full_name,
            &contact.address,
            &contact.phone,
            &contact.email,
        ]
        .iter()
        .all(|field| field.is_empty())
        {
            return Err("The contact is empty.");
        }
        put(&mut self.contacts, index, contact);
        Ok(())
    }

    fn save_api_key(
        &mut self,
        input: &Value,
        requested: Option<&str>,
        agents: Option<Option<Vec<String>>>,
    ) -> Result<(), &'static str> {
        let index = position(&self.api_keys, requested, |key| &key.item)?;
        let previous = index.map(|index| &self.api_keys[index]);
        let item = Item::edited(previous.map(|key| &key.item), agents);
        let name = trimmed(&input["name"], TEXT_LIMIT)?;
        if name.len() > 64
            || !name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err("Enter a valid API key name.");
        }
        let key = replacement(
            input.get("key").ok_or(INVALID)?,
            previous.map(|key| key.key.as_str()),
            8192,
        )?
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or("An API key is required.")?;
        if self.api_keys.iter().any(|other| {
            other.item.id != item.id
                && other.name == name
                && match (&item.agents, &other.item.agents) {
                    (None, None) => true,
                    (Some(allowed), Some(other)) => allowed.iter().any(|id| other.contains(id)),
                    _ => false,
                }
        }) {
            return Err("That API key name is already used for this scope.");
        }
        let entry = ApiKey {
            item,
            name,
            key: key.into(),
            notes: trimmed(&input["notes"], NOTES_LIMIT)?,
        };
        put(&mut self.api_keys, index, entry);
        Ok(())
    }

    pub(super) fn delete(&mut self, id: &str) -> Result<(), &'static str> {
        let mut removed = false;
        let mut keep = |item: &Item| {
            removed |= item.id == id;
            item.id != id
        };
        self.logins.retain(|row| keep(&row.item));
        self.cards.retain(|row| keep(&row.item));
        self.contacts.retain(|row| keep(&row.item));
        self.api_keys.retain(|row| keep(&row.item));
        if !removed {
            return Err(MISSING);
        }
        for card in &mut self.cards {
            if card.billing_contact_id.as_deref() == Some(id) {
                card.billing_contact_id = None;
            }
        }
        Ok(())
    }

    pub(super) fn reveal(&self, input: &Value) -> Result<&str, &'static str> {
        let id = id(&input["id"])?;
        match input["field"].as_str() {
            Some("password") => self
                .logins
                .iter()
                .find(|row| row.item.id == id)
                .map(|row| row.password.as_str()),
            Some("number") => self
                .cards
                .iter()
                .find(|row| row.item.id == id)
                .map(|row| row.number.as_str()),
            Some("securityCode") => self
                .cards
                .iter()
                .find(|row| row.item.id == id)
                .map(|row| row.security_code.as_str()),
            Some("key") => self
                .api_keys
                .iter()
                .find(|row| row.item.id == id)
                .map(|row| row.key.as_str()),
            _ => return Err(INVALID),
        }
        .ok_or(MISSING)
    }

    pub(super) fn import_login(
        &mut self,
        website_text: &str,
        username: &str,
        password: &str,
        notes: &str,
        key: &str,
    ) -> bool {
        let Some(url) = website(website_text) else {
            return false;
        };
        if crate::js::len(website_text) > TEXT_LIMIT
            || crate::js::len(username) > TEXT_LIMIT
            || crate::js::len(password) > PASSWORD_LIMIT
            || password.trim().is_empty()
        {
            return false;
        }
        let two_step_key = super::totp::normalize(key);
        if let Some(saved) = self.logins.iter_mut().find(|login| {
            login.username == username
                && login.password == password
                && same_site(&login.website, &url, true)
        }) {
            if saved.two_step_key.is_none() && two_step_key.is_some() {
                saved.two_step_key = two_step_key;
                return true;
            }
            return false;
        }
        let mut notes = notes.to_owned();
        let mut units = 0;
        if let Some((end, _)) = notes.char_indices().find(|(_, ch)| {
            units += ch.len_utf16();
            units > NOTES_LIMIT
        }) {
            notes.truncate(end);
        }
        self.logins.push(Login {
            item: Item::new(),
            website: website_text.into(),
            username: username.into(),
            password: password.into(),
            notes,
            two_step_key,
        });
        true
    }
}
