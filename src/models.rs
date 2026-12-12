use anyhow::{Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bigdecimal::{BigDecimal, ParseBigDecimalError};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use lettre::Message;
use lettre::message::header::ContentType;
use lettre::message::{Attachment, MultiPart, SinglePart};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt::{Debug, Display};
use std::ops::Deref;
use std::str::FromStr;
use utoipa::{PartialSchema, ToSchema};

use crate::{email, hashids};

base64_serde_type!(Base64Standard, STANDARD);

/// Special i32 that is encoded / decoded to a short
/// unique id on json serialization / deserialization.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(transparent)]
pub(crate) struct EventId(i32);

impl EventId {
    pub(crate) fn get_ref(&self) -> &i32 {
        &self.0
    }

    pub(crate) fn into_inner(self) -> i32 {
        self.0
    }
}

impl Display for EventId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl Deref for EventId {
    type Target = i32;

    fn deref(&self) -> &i32 {
        &self.0
    }
}

impl Serialize for EventId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let id = u64::try_from(self.0).map_err(serde::ser::Error::custom)?;
        serializer.serialize_str(&hashids::encode(&[id]))
    }
}

impl<'de> Deserialize<'de> for EventId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        let ids = hashids::decode(value).map_err(serde::de::Error::custom)?;
        let id = i32::try_from(ids[0]).map_err(serde::de::Error::custom)?;
        Ok(EventId(id))
    }
}

impl From<i32> for EventId {
    fn from(value: i32) -> Self {
        Self(value)
    }
}

// `EventId` serializes as a hashids string, so the schema must be a string,
// not the underlying integer.
impl PartialSchema for EventId {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .into()
    }
}

impl ToSchema for EventId {}

#[derive(Serialize, Deserialize, Debug, Clone, ToSchema)]
pub(crate) struct Event {
    pub(crate) id: EventId,
    pub(crate) created: DateTime<Utc>,
    pub(crate) closed: Option<DateTime<Utc>>,
    #[serde(rename = "type")]
    pub(crate) event_type: EventType,
    #[serde(rename = "status")]
    pub(crate) lifecycle_status: LifecycleStatus,
    pub(crate) name: String,
    pub(crate) sort_index: i16,
    pub(crate) short_description: String,
    pub(crate) description: String,
    pub(crate) image: String,
    pub(crate) light: bool,
    pub(crate) dates: Vec<DateTime<Utc>>,
    pub(crate) custom_date: Option<String>,
    pub(crate) duration_in_minutes: i16,
    pub(crate) max_subscribers: i16,
    pub(crate) max_waiting_list: i16,
    #[schema(value_type = String)]
    pub(crate) price_member: BigDecimal,
    #[schema(value_type = String)]
    pub(crate) price_non_member: BigDecimal,
    #[schema(value_type = Option<String>)]
    pub(crate) cost_per_date: Option<BigDecimal>,
    pub(crate) location: String,
    pub(crate) booking_template: String,
    pub(crate) payment_account: Option<String>,
    pub(crate) alt_booking_button_text: Option<String>,
    pub(crate) alt_email_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) manager_recipients: Option<Vec<String>>,
    pub(crate) external_operator: bool,
    pub(crate) reminder_enabled: bool,
    pub(crate) custom_fields: Vec<EventCustomField>,
    pub(crate) payment_method: PaymentMethod,
    pub(crate) subscribers: Option<Vec<EventSubscription>>,
}

impl Event {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: i32,
        created: DateTime<Utc>,
        closed: Option<DateTime<Utc>>,
        event_type: EventType,
        lifecycle_status: LifecycleStatus,
        name: String,
        sort_index: i16,
        short_description: String,
        description: String,
        image: String,
        light: bool,
        dates: Vec<DateTime<Utc>>,
        custom_date: Option<String>,
        duration_in_minutes: i16,
        max_subscribers: i16,
        max_waiting_list: i16,
        price_member: BigDecimal,
        price_non_member: BigDecimal,
        cost_per_date: Option<BigDecimal>,
        location: String,
        booking_template: String,
        payment_account: Option<String>,
        alt_booking_button_text: Option<String>,
        alt_email_address: Option<String>,
        external_operator: bool,
        reminder_enabled: bool,
        custom_fields: Vec<EventCustomField>,
        payment_method: PaymentMethod,
    ) -> Self {
        Self {
            id: id.into(),
            created,
            closed,
            event_type,
            lifecycle_status,
            name,
            sort_index,
            short_description,
            description,
            image,
            light,
            dates,
            custom_date,
            duration_in_minutes,
            max_subscribers,
            max_waiting_list,
            price_member: price_member.round(2),
            price_non_member: price_non_member.round(2),
            cost_per_date: cost_per_date.map(|cost| cost.round(2)),
            location,
            booking_template,
            payment_account,
            alt_booking_button_text,
            alt_email_address,
            manager_recipients: None,
            external_operator,
            reminder_enabled,
            custom_fields,
            payment_method,
            subscribers: None,
        }
    }

    /// Total booking price: base price multiplied by the value of the
    /// single price-relevant custom field (if any).  Missing or
    /// unparseable values fall back to the base price — the booking-time
    /// validation path raises the user-facing error.
    pub(crate) fn total_price(&self, is_member: bool, custom_values: &[String]) -> BigDecimal {
        BookingCustomFieldValues::from_event_fields(&self.custom_fields, custom_values).total_price(
            &self.price_member,
            &self.price_non_member,
            is_member,
        )
    }

    /// Returns the parsed `i32` value of the price-relevant custom field,
    /// or `None` if there is no price-relevant field or the value is
    /// missing/unparseable.
    pub(crate) fn price_relevant_multiplier(&self, custom_values: &[String]) -> Option<i32> {
        BookingCustomFieldValues::from_event_fields(&self.custom_fields, custom_values)
            .price_relevant_multiplier()
    }

    pub(crate) fn subject_prefix(&self) -> String {
        self.event_type.subject_prefix()
    }

    pub(crate) async fn get_associated_email_account(
        &self,
        email_gateway: &impl email::EmailGateway,
    ) -> Result<EmailAccount> {
        email_gateway.account_by_type(self.event_type.into()).await
    }
}

#[derive(Serialize, Deserialize, Default, Debug, ToSchema)]
pub(crate) struct PartialEvent {
    pub(crate) id: Option<EventId>,
    pub(crate) closed: Option<DateTime<Utc>>,
    #[serde(rename = "type")]
    pub(crate) event_type: Option<EventType>,
    #[serde(rename = "status")]
    pub(crate) lifecycle_status: Option<LifecycleStatus>,
    pub(crate) name: Option<String>,
    pub(crate) sort_index: Option<i16>,
    pub(crate) short_description: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) image: Option<String>,
    pub(crate) light: Option<bool>,
    pub(crate) dates: Option<Vec<DateTime<Utc>>>,
    pub(crate) custom_date: Option<String>,
    pub(crate) duration_in_minutes: Option<i16>,
    pub(crate) max_subscribers: Option<i16>,
    pub(crate) max_waiting_list: Option<i16>,
    #[schema(value_type = Option<String>)]
    pub(crate) price_member: Option<BigDecimal>,
    #[schema(value_type = Option<String>)]
    pub(crate) price_non_member: Option<BigDecimal>,
    #[schema(value_type = Option<String>)]
    pub(crate) cost_per_date: Option<BigDecimal>,
    pub(crate) location: Option<String>,
    pub(crate) booking_template: Option<String>,
    pub(crate) payment_account: Option<String>,
    pub(crate) alt_booking_button_text: Option<String>,
    pub(crate) alt_email_address: Option<String>,
    pub(crate) manager_recipients: Option<Vec<String>>,
    pub(crate) external_operator: Option<bool>,
    pub(crate) reminder_enabled: Option<bool>,
    pub(crate) custom_fields: Option<Vec<EventCustomField>>,
    pub(crate) payment_method: Option<PaymentMethod>,
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, sqlx::Type, ToSchema)]
#[sqlx(type_name = "event_type")]
pub(crate) enum EventType {
    Fitness,
    Events,
}

impl EventType {
    pub(crate) fn subject_prefix(&self) -> String {
        format!(
            "[{}@SVE]",
            match self {
                EventType::Fitness => "Fitness",
                EventType::Events => "Events",
            }
        )
    }
}

impl From<EventType> for &str {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::Fitness => "Fitness",
            EventType::Events => "Events",
        }
    }
}

impl From<EventType> for NewsTopic {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::Fitness => Self::Fitness,
            EventType::Events => Self::Events,
        }
    }
}

impl From<EventType> for EmailType {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::Fitness => Self::Fitness,
            EventType::Events => Self::Events,
        }
    }
}

impl From<EventType> for MessageType {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::Fitness => Self::Fitness,
            EventType::Events => Self::Events,
        }
    }
}

impl FromStr for EventType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Fitness" => Ok(Self::Fitness),
            "Events" => Ok(Self::Events),
            other => bail!("Invalid type {}", other),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, sqlx::Type, ToSchema)]
#[sqlx(type_name = "lifecycle_status")]
pub(crate) enum LifecycleStatus {
    /// Not visible and not bookable.
    /// Used to prepare a new event - deletion is possible
    Draft,

    /// Visible and bookable via next.sv-eutingen.de (previous beta).
    /// No longer deletable - can only be archived by closing the event
    Review,

    /// Visible and bookable via sv-eutingen.de.
    /// No longer deletable - can only be archived by closing the event
    Published,

    /// No longer visible but bookable (via rest call).
    /// Edit & Communication (Confirmation email, etc.) is still possible.
    /// No longer deletable - can only be archived by closing the event
    Running,

    /// No longer visible and no longer bookable.
    /// Communication (Confirmation email, etc.) is still possible.
    /// No longer deletable - can only be archived by closing the event
    Finished,

    /// Closed and only usable as draft for new events.
    Closed,

    /// Archived and only there for a complete history.
    Archived,
}

impl LifecycleStatus {
    pub(crate) fn is_bookable(self) -> bool {
        matches!(
            self,
            LifecycleStatus::Review | LifecycleStatus::Published | LifecycleStatus::Running
        )
    }
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, PartialEq, sqlx::Type, ToSchema)]
#[sqlx(type_name = "payment_method")]
pub(crate) enum PaymentMethod {
    BankTransfer,
    SepaDirectDebit,
}

impl FromStr for LifecycleStatus {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "draft" => Ok(Self::Draft),
            "review" => Ok(Self::Review),
            "published" => Ok(Self::Published),
            "running" => Ok(Self::Running),
            "finished" => Ok(Self::Finished),
            "closed" => Ok(Self::Closed),
            "archived" => Ok(Self::Archived),
            other => bail!("Invalid lifecycle status {}", other),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Copy, Clone, sqlx::Type, ToSchema)]
#[sqlx(type_name = "event_cf_type")]
pub(crate) enum EventCustomFieldType {
    Text,
    Number,
}

#[derive(Serialize, Deserialize, Debug, Clone, ToSchema)]
pub(crate) struct EventCustomField {
    pub(crate) id: i32,
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) cf_type: EventCustomFieldType,
    pub(crate) min_value: Option<i32>,
    pub(crate) max_value: Option<i32>,
    pub(crate) price_relevant: bool,
}

impl EventCustomField {
    pub(crate) fn new(
        id: i32,
        name: String,
        cf_type: EventCustomFieldType,
        min_value: Option<i32>,
        max_value: Option<i32>,
        price_relevant: bool,
    ) -> Self {
        Self {
            id,
            name,
            cf_type,
            min_value,
            max_value,
            price_relevant,
        }
    }
}

/// The custom values supplied with a booking together with the
/// price-relevance metadata of their fields.  Bundling the two avoids
/// passing parallel `[Option<String>; 4]` / `[bool; 4]` arrays around.
#[derive(Debug, Clone, Default)]
pub(crate) struct BookingCustomFieldValues {
    pub(crate) values: [Option<String>; 4],
    pub(crate) price_relevant: [bool; 4],
}

impl BookingCustomFieldValues {
    pub(crate) fn new(values: [Option<String>; 4], price_relevant: [bool; 4]) -> Self {
        Self {
            values,
            price_relevant,
        }
    }

    pub(crate) fn from_event_fields(custom_fields: &[EventCustomField], values: &[String]) -> Self {
        let mut result = Self::default();
        for (i, field) in custom_fields.iter().enumerate().take(4) {
            result.price_relevant[i] = field.price_relevant;
            result.values[i] = values.get(i).cloned();
        }
        result
    }

    /// Total price based on the member/non-member base price and the
    /// value of the single price-relevant custom field (if any).  Missing
    /// or unparseable values fall back to the base price.
    pub(crate) fn total_price(
        &self,
        price_member: &BigDecimal,
        price_non_member: &BigDecimal,
        is_member: bool,
    ) -> BigDecimal {
        let base = match is_member {
            true => price_member,
            false => price_non_member,
        };

        match self.price_relevant_multiplier() {
            Some(n) => base * BigDecimal::from(n),
            None => base.clone(),
        }
    }

    /// Returns the parsed `i32` value of the price-relevant custom field,
    /// or `None` if there is no price-relevant field or the value is
    /// missing/unparseable.
    pub(crate) fn price_relevant_multiplier(&self) -> Option<i32> {
        self.price_relevant
            .iter()
            .position(|&price_relevant| price_relevant)
            .and_then(|i| self.values[i].as_ref())
            .and_then(|v| v.parse::<i32>().ok())
    }
}

#[derive(Deserialize, Debug, ToSchema)]
pub(crate) struct EventBooking {
    pub(crate) event_id: EventId,
    pub(crate) first_name: String,
    pub(crate) last_name: String,
    pub(crate) street: String,
    pub(crate) city: String,
    pub(crate) email: String,
    pub(crate) phone: Option<String>,
    pub(crate) member: Option<bool>,
    pub(crate) updates: Option<bool>,
    pub(crate) comments: Option<String>,
    pub(crate) custom_values: Vec<String>,
    pub(crate) token: Option<String>,
    #[schema(pattern = "^[A-Z]{2}[0-9]{2}[A-Z0-9]{1,30}$")]
    pub(crate) iban: Option<String>,
}

impl EventBooking {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        event_id: i32,
        first_name: String,
        last_name: String,
        street: String,
        city: String,
        email: String,
        phone: Option<String>,
        member: Option<bool>,
        updates: Option<bool>,
        comments: Option<String>,
        custom_values: Vec<String>,
        iban: Option<String>,
    ) -> Self {
        Self {
            event_id: event_id.into(),
            first_name,
            last_name,
            street,
            city,
            email,
            phone,
            member,
            updates,
            comments,
            custom_values,
            token: None,
            iban,
        }
    }

    pub(crate) fn is_member(&self) -> bool {
        self.member.unwrap_or(false)
    }

    pub(crate) fn total_price(&self, event: &Event) -> BigDecimal {
        event.total_price(self.is_member(), &self.custom_values)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, ToSchema)]
pub(crate) struct EventCounter {
    pub(crate) id: EventId,
    pub(crate) max_subscribers: i16,
    pub(crate) max_waiting_list: i16,
    pub(crate) subscribers: i16,
    pub(crate) waiting_list: i16,
}

impl EventCounter {
    pub(crate) fn new(
        id: i32,
        max_subscribers: i16,
        max_waiting_list: i16,
        subscribers: i16,
        waiting_list: i16,
    ) -> Self {
        Self {
            id: id.into(),
            max_subscribers,
            max_waiting_list,
            subscribers,
            waiting_list,
        }
    }

    pub(crate) fn is_booked_up(&self) -> bool {
        if self.max_subscribers == -1 {
            return false;
        }
        self.subscribers >= self.max_subscribers && self.waiting_list >= self.max_waiting_list
    }
}

#[derive(Serialize, Debug, ToSchema)]
pub(crate) struct BookingResponse {
    pub(crate) success: bool,
    message: String,
    counter: Vec<EventCounter>,
    #[serde(skip_serializing_if = "is_false")]
    requires_iban: bool,
}

impl BookingResponse {
    pub(crate) fn success(message: &str, counter: Vec<EventCounter>) -> Self {
        Self {
            success: true,
            message: message.into(),
            counter,
            requires_iban: false,
        }
    }

    pub(crate) fn failure(message: &str) -> Self {
        Self {
            success: false,
            message: message.into(),
            counter: Vec::new(),
            requires_iban: false,
        }
    }

    pub(crate) fn requires_iban(message: &str) -> Self {
        Self {
            success: false,
            message: message.into(),
            counter: Vec::new(),
            requires_iban: true,
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, ToSchema)]
pub(crate) struct EventSubscription {
    pub(crate) id: i32,
    pub(crate) created: DateTime<Utc>,
    pub(crate) first_name: String,
    pub(crate) last_name: String,
    pub(crate) street: String,
    pub(crate) city: String,
    pub(crate) email: String,
    pub(crate) phone: Option<String>,
    pub(crate) enrolled: bool,
    pub(crate) member: bool,
    pub(crate) payment_id: String,
    pub(crate) payment_confirmed_at: Option<DateTime<Utc>>,
    pub(crate) sepa_exported_at: Option<DateTime<Utc>>,
    pub(crate) iban: Option<String>,
    pub(crate) comment: Option<String>,
    pub(crate) custom_values: Vec<String>,
}

impl EventSubscription {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: i32,
        created: DateTime<Utc>,
        first_name: String,
        last_name: String,
        street: String,
        city: String,
        email: String,
        phone: Option<String>,
        enrolled: bool,
        member: bool,
        payment_id: String,
        payment_confirmed_at: Option<DateTime<Utc>>,
        sepa_exported_at: Option<DateTime<Utc>>,
        iban: Option<String>,
        comment: Option<String>,
        custom_values: Vec<String>,
    ) -> Self {
        Self {
            id,
            created,
            first_name,
            last_name,
            street,
            city,
            email,
            phone,
            enrolled,
            member,
            payment_id,
            payment_confirmed_at,
            sepa_exported_at,
            iban,
            comment,
            custom_values,
        }
    }

    pub(crate) fn total_price(&self, event: &Event) -> BigDecimal {
        event.total_price(self.member, &self.custom_values)
    }
}

#[derive(Deserialize, Debug, ToSchema)]
pub(crate) struct EventEmail {
    pub(crate) event_id: EventId,
    pub(crate) bookings: bool,
    pub(crate) waiting_list: bool,
    pub(crate) prebooking_event_id: Option<EventId>,
    pub(crate) subject: String,
    pub(crate) body: String,
    pub(crate) attachments: Option<Vec<EmailAttachment>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, ToSchema)]
pub(crate) struct NewsSubscription {
    pub(crate) email: String,
    #[serde(rename = "types")]
    pub(crate) topics: Vec<NewsTopic>,
    pub(crate) token: Option<String>,
}

impl NewsSubscription {
    pub(crate) fn new(email: String, topics: Vec<NewsTopic>) -> NewsSubscription {
        NewsSubscription {
            email,
            topics,
            token: None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Eq, PartialEq, Clone, Copy, Hash, ToSchema)]
pub(crate) enum NewsTopic {
    General,
    Events,
    Fitness,
}

impl NewsTopic {
    pub(crate) fn display_name(&self) -> &str {
        match self {
            NewsTopic::General => "Allgemein",
            NewsTopic::Events => "Events",
            NewsTopic::Fitness => "Fitness",
        }
    }
}

impl From<NewsTopic> for &str {
    fn from(topic: NewsTopic) -> Self {
        match topic {
            NewsTopic::General => "General",
            NewsTopic::Events => "Events",
            NewsTopic::Fitness => "Fitness",
        }
    }
}

impl FromStr for NewsTopic {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "General" => Ok(Self::General),
            "Events" => Ok(Self::Events),
            "Fitness" => Ok(Self::Fitness),
            other => bail!("Invalid topic {}", other),
        }
    }
}

impl From<NewsTopic> for EmailType {
    fn from(topic: NewsTopic) -> Self {
        match topic {
            NewsTopic::General => Self::Info,
            NewsTopic::Events => Self::Events,
            NewsTopic::Fitness => Self::Fitness,
        }
    }
}

impl From<NewsTopic> for MessageType {
    fn from(topic: NewsTopic) -> Self {
        match topic {
            NewsTopic::General => Self::General,
            NewsTopic::Events => Self::Events,
            NewsTopic::Fitness => Self::Fitness,
        }
    }
}

#[derive(Serialize, Debug, Clone, ToSchema)]
pub(crate) struct Appointment {
    pub(crate) id: Option<String>,
    pub(crate) sort_index: u32,
    pub(crate) title: Option<String>,
    pub(crate) link: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) start_date: Option<NaiveDate>,
    pub(crate) end_date: Option<NaiveDate>,
    pub(crate) start_date_time: Option<NaiveDateTime>,
    pub(crate) end_date_time: Option<NaiveDateTime>,
}

impl Appointment {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: Option<String>,
        sort_index: u32,
        title: Option<String>,
        link: Option<String>,
        description: Option<String>,
        start_date: Option<NaiveDate>,
        end_date: Option<NaiveDate>,
        start_date_time: Option<NaiveDateTime>,
        end_date_time: Option<NaiveDateTime>,
    ) -> Self {
        Self {
            id,
            sort_index,
            title,
            link,
            description,
            start_date,
            end_date,
            start_date_time,
            end_date_time,
        }
    }
}

#[derive(Deserialize, Clone)]
pub(crate) struct EmailAccount {
    #[serde(rename = "type")]
    pub(crate) email_type: EmailType,
    pub(crate) address: String,
    #[serde(with = "Base64Standard")]
    pub(crate) password: Vec<u8>,
}

impl EmailAccount {
    #[cfg(test)]
    pub(crate) fn new_for_test(email_type: EmailType, address: &str) -> Self {
        Self {
            email_type,
            address: address.to_string(),
            password: Vec::new(),
        }
    }
}

#[derive(Deserialize, PartialEq, Eq, Hash, Debug, Clone)]
pub(crate) enum EmailType {
    Fitness,
    Events,
    Info,
    Kunstrasen,
    Jugendturnier,
    Mitglieder,
}

#[derive(Deserialize, Debug, ToSchema)]
pub(crate) struct ContactMessage {
    #[serde(rename = "type")]
    pub(crate) message_type: MessageType,
    pub(crate) to: String,
    pub(crate) name: String,
    pub(crate) email: String,
    pub(crate) phone: Option<String>,
    pub(crate) message: String,
    pub(crate) token: Option<String>,
}

#[derive(Deserialize, Debug, ToSchema)]
pub(crate) struct Email {
    #[serde(rename = "type")]
    pub(crate) message_type: MessageType,
    pub(crate) to: String,
    pub(crate) subject: String,
    pub(crate) content: String,
    pub(crate) attachments: Option<Vec<EmailAttachment>>,
    pub(crate) html_content: Option<String>,
    pub(crate) bcc: Option<String>,
}

impl Email {
    pub(crate) fn new(
        message_type: MessageType,
        to: String,
        subject: String,
        content: String,
        attachments: Option<Vec<EmailAttachment>>,
    ) -> Self {
        Self {
            message_type,
            to,
            subject,
            content,
            attachments,
            html_content: None,
            bcc: None,
        }
    }

    pub(crate) fn with_html(mut self, html_content: String) -> Self {
        self.html_content = Some(html_content);
        self
    }

    pub(crate) fn with_bcc(mut self, bcc: String) -> Self {
        self.bcc = Some(bcc);
        self
    }

    pub(crate) fn into_message(
        self,
        email_account: &EmailAccount,
        email_gateway: &impl email::EmailGateway,
    ) -> Result<Message> {
        let mut message_builder = email_gateway
            .build_message(email_account)?
            .to(self.to.parse()?)
            .subject(self.subject);

        if let Some(ref bcc_addr) = self.bcc {
            message_builder = message_builder.bcc(bcc_addr.parse()?);
        }

        let Self {
            content,
            html_content,
            attachments,
            ..
        } = self;

        let message = match (html_content, attachments) {
            (None, None) => message_builder.singlepart(SinglePart::plain(content))?,
            (Some(html), None) => {
                message_builder.multipart(MultiPart::alternative_plain_html(content, html))?
            }
            (None, Some(attachments)) => {
                let mut multi_part = MultiPart::mixed().singlepart(SinglePart::plain(content));
                for attachment in attachments {
                    let filename = attachment.name;
                    let content = STANDARD.decode(&attachment.data)?;
                    let content_type = ContentType::parse(&attachment.mime_type)?;
                    multi_part = multi_part
                        .singlepart(Attachment::new(filename).body(content, content_type));
                }
                message_builder.multipart(multi_part)?
            }
            (Some(html), Some(attachments)) => {
                let mut mixed =
                    MultiPart::mixed().multipart(MultiPart::alternative_plain_html(content, html));
                for attachment in attachments {
                    let filename = attachment.name;
                    let content = STANDARD.decode(&attachment.data)?;
                    let content_type = ContentType::parse(&attachment.mime_type)?;
                    mixed = mixed.singlepart(Attachment::new(filename).body(content, content_type));
                }
                message_builder.multipart(mixed)?
            }
        };

        Ok(message)
    }
}

#[derive(Deserialize, Debug, Clone, ToSchema)]
pub(crate) struct EmailAttachment {
    pub(crate) name: String,
    pub(crate) mime_type: String,
    pub(crate) data: String,
}

#[derive(Deserialize, PartialEq, Debug, Clone, Copy, ToSchema)]
pub(crate) enum MessageType {
    General,
    Events,
    Fitness,
    Kunstrasen,
    Mitglieder,
}

impl From<MessageType> for EmailType {
    fn from(message_type: MessageType) -> Self {
        match message_type {
            MessageType::General => Self::Info,
            MessageType::Events => Self::Events,
            MessageType::Fitness => Self::Fitness,
            MessageType::Kunstrasen => Self::Kunstrasen,
            MessageType::Mitglieder => Self::Mitglieder,
        }
    }
}

fn is_false(v: &bool) -> bool {
    !v
}

#[derive(Debug)]
pub(crate) struct SepaPaymentNotAllowed;

impl std::fmt::Display for SepaPaymentNotAllowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cannot update payment for SEPA bookings")
    }
}

impl std::error::Error for SepaPaymentNotAllowed {}

#[derive(Debug)]
pub(crate) enum SepaExportError {
    NotASepaEvent,
    NoBookingsAvailable,
    BicLookupFailed(String),
    ConfigIncomplete,
}

impl std::fmt::Display for SepaExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SepaExportError::NotASepaEvent => write!(f, "Event does not support SEPA direct debit"),
            SepaExportError::NoBookingsAvailable => {
                write!(f, "No bookings available for SEPA export")
            }
            SepaExportError::BicLookupFailed(msg) => write!(f, "{}", msg),
            SepaExportError::ConfigIncomplete => write!(f, "SEPA config incomplete."),
        }
    }
}

impl std::error::Error for SepaExportError {}

#[derive(Serialize, Debug, PartialEq, Clone)]
pub(crate) struct VerifyPaymentBookingRecord {
    pub(crate) booking_id: i32,
    pub(crate) event_name: String,
    pub(crate) full_name: String,
    pub(crate) price: BigDecimal,
    pub(crate) payment_id: String,
    pub(crate) canceled: Option<DateTime<Utc>>,
    pub(crate) enrolled: bool,
    pub(crate) payment_confirmed_at: Option<DateTime<Utc>>,
}

impl VerifyPaymentBookingRecord {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        booking_id: i32,
        event_name: String,
        full_name: String,
        price: BigDecimal,
        payment_id: String,
        canceled: Option<DateTime<Utc>>,
        enrolled: bool,
        payment_confirmed_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            booking_id,
            event_name,
            full_name,
            price: price.round(2),
            payment_id,
            canceled,
            enrolled,
            payment_confirmed_at,
        }
    }
}

#[derive(Debug, Serialize, PartialEq, ToSchema)]
pub(crate) struct VerifyPaymentResult {
    title: String,
    values: Vec<String>,
}

impl VerifyPaymentResult {
    pub(crate) fn new(title: String, values: Vec<String>) -> Self {
        Self { title, values }
    }
}

#[derive(Serialize, Debug, ToSchema)]
pub(crate) struct UnpaidEventBooking {
    pub(crate) event_id: EventId,
    pub(crate) event_name: String,
    pub(crate) booking_id: i32,
    pub(crate) booking_date: DateTime<Utc>,
    pub(crate) first_name: String,
    pub(crate) last_name: String,
    pub(crate) email: String,
    #[schema(value_type = String)]
    pub(crate) price: BigDecimal,
    pub(crate) payment_id: String,
    pub(crate) due_in_days: Option<i64>,
    pub(crate) payment_reminder_sent: Option<DateTime<Utc>>,
}

impl UnpaidEventBooking {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        event_id: EventId,
        event_name: String,
        booking_id: i32,
        booking_date: DateTime<Utc>,
        first_name: String,
        last_name: String,
        email: String,
        price: BigDecimal,
        payment_id: String,
        due_in_days: Option<i64>,
        payment_reminder_sent: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            event_id,
            event_name,
            booking_id,
            booking_date,
            first_name,
            last_name,
            email,
            price: price.round(2),
            payment_id,
            due_in_days,
            payment_reminder_sent,
        }
    }
}

pub(crate) trait ToEuro {
    fn to_euro_without_symbol(&self) -> String;

    fn to_euro(&self) -> String {
        format!("{} €", self.to_euro_without_symbol())
    }
}

pub(crate) trait FromEuro {
    fn parse_euro_without_symbol(&self) -> Result<BigDecimal, ParseBigDecimalError>;
}

impl ToEuro for BigDecimal {
    fn to_euro_without_symbol(&self) -> String {
        let formatted = format!("{:.2}", self);
        formatted.replace('.', ",")
    }
}

impl FromEuro for String {
    fn parse_euro_without_symbol(&self) -> Result<BigDecimal, ParseBigDecimalError> {
        BigDecimal::from_str(&self.replace('.', "").replace(',', "."))
    }
}

impl FromEuro for &str {
    fn parse_euro_without_symbol(&self) -> Result<BigDecimal, ParseBigDecimalError> {
        self.to_string().parse_euro_without_symbol()
    }
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct MembershipApplication {
    pub(crate) salutation: String,
    pub(crate) first_name: String,
    pub(crate) last_name: String,
    pub(crate) street: String,
    pub(crate) zipcode: String,
    pub(crate) city: String,
    pub(crate) email: String,
    pub(crate) phone: String,
    pub(crate) gender: String,
    #[schema(pattern = "^\\d{2}\\.\\d{2}\\.\\d{4}$")]
    pub(crate) birthday: String,
    #[serde(skip, default = "default_start_date")]
    pub(crate) start_date: NaiveDate,
    #[schema(pattern = "^[A-Z]{2}[0-9]{2}[A-Z0-9]{1,30}$")]
    pub(crate) iban: String,
    pub(crate) account_owner: String,
    pub(crate) membership_type: MembershipType,
    pub(crate) family_members: Option<Vec<MembershipFamilyMember>>,
    pub(crate) newsletter: bool,
    pub(crate) token: Option<String>,
}

fn default_start_date() -> NaiveDate {
    Utc::now().date_naive()
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct MembershipFamilyMember {
    pub(crate) first_name: String,
    pub(crate) last_name: String,
    #[schema(pattern = "^\\d{2}\\.\\d{2}\\.\\d{4}$")]
    pub(crate) birthday: String,
}

#[derive(Deserialize, ToSchema)]
pub(crate) enum MembershipType {
    Fitness,
    Family,
    AdultActive,
    AdultSuporting,
    AdultPremium,
    Youth,
    Free,
}

impl MembershipType {
    pub(crate) fn get_label(&self) -> &'static str {
        match self {
            MembershipType::Fitness => "Sparte Fitness",
            MembershipType::Family => "Familienbeitrag beliebige Kinder",
            MembershipType::AdultActive => "Aktiver Erwachsener",
            MembershipType::AdultSuporting => "Fördermitglied Erwachsener",
            MembershipType::AdultPremium => "Premiummitglied Erwachsener",
            MembershipType::Youth => "Kind, Jugendliche(r)",
            MembershipType::Free => "Beitragsfrei",
        }
    }

    pub(crate) fn get_department(&self) -> &'static str {
        match self {
            MembershipType::Fitness => "Fitness",
            _ => "Hauptverein",
        }
    }

    /// DFBnet product name of the membership type, as expected by the DVH
    /// profile import.
    pub(crate) fn get_dfb_due(&self) -> &'static str {
        match self {
            MembershipType::Fitness => "Sparte Fitness Jahr",
            MembershipType::Family => "Familienbeitrag beliebige Kinder Jahr",
            MembershipType::AdultActive => "Aktiver Erwachsener Jahr",
            MembershipType::AdultSuporting => "Fördermitglied Erwachsener Jahr",
            MembershipType::AdultPremium => "Premiummitglied Erwachsener Jahr",
            MembershipType::Youth => "Kind, Jugendliche(r) Jahr",
            MembershipType::Free => "Beitragsfrei Jahr",
        }
    }

    /// Mitgliedschaftstyp as expected by the DVH profile import.
    pub(crate) fn get_dvh_membership_type(&self) -> &'static str {
        match self {
            MembershipType::AdultSuporting => "Passive",
            _ => "Active",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bigdecimal::FromPrimitive;
    use pretty_assertions::assert_eq;

    #[test]
    fn test_price() {
        let member = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            Vec::new(),
            None,
        );
        let no_member = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            None,
            None,
            None,
            Vec::new(),
            None,
        );

        let event = new_event("59.0", "69");
        let price = member.total_price(&event);
        assert_eq!(price, BigDecimal::from_i8(59).unwrap());
        assert_eq!(price.to_euro(), "59,00 €");
        let price = no_member.total_price(&event);
        assert_eq!(price, BigDecimal::from_i8(69).unwrap());
        assert_eq!(price.to_euro(), "69,00 €");

        let event = new_event("5.99", "9.99");
        let price = member.total_price(&event);
        assert_eq!(price, BigDecimal::from_str("5.99").unwrap());
        assert_eq!(price.to_euro(), "5,99 €");
        let price = no_member.total_price(&event);
        assert_eq!(price, BigDecimal::from_str("9.99").unwrap());
        assert_eq!(price.to_euro(), "9,99 €");
    }

    #[test]
    fn test_total_price() {
        let price_relevant_field = EventCustomField::new(
            0,
            String::from("Anzahl"),
            EventCustomFieldType::Number,
            None,
            None,
            true,
        );

        let event =
            new_event_with_custom_fields("25.0", "25.0", vec![price_relevant_field.clone()]);

        // base × 8 = 200.00 (weinwanderung case)
        let booking = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            vec![String::from("8")],
            None,
        );
        let price = booking.total_price(&event);
        assert_eq!(price, BigDecimal::from(200));
        assert_eq!(price.to_euro(), "200,00 €");

        // missing value -> base price
        let booking_missing = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            Vec::new(),
            None,
        );
        let price = booking_missing.total_price(&event);
        assert_eq!(price, BigDecimal::from(25));

        // unparseable value -> base price
        let booking_unparseable = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            vec![String::from("abc")],
            None,
        );
        let price = booking_unparseable.total_price(&event);
        assert_eq!(price, BigDecimal::from(25));

        // value = 0 -> 0.00
        let booking_zero = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            vec![String::from("0")],
            None,
        );
        let price = booking_zero.total_price(&event);
        assert_eq!(price, BigDecimal::from(0));
        assert_eq!(price.to_euro(), "0,00 €");

        // base unchanged when no field is price-relevant
        let event_no_pr = new_event("59.0", "69");
        let booking_no_pr = EventBooking::new(
            0,
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            Some(true),
            None,
            None,
            vec![String::from("8")],
            None,
        );
        let price = booking_no_pr.total_price(&event_no_pr);
        assert_eq!(price, BigDecimal::from_i8(59).unwrap());
    }

    #[test]
    fn test_subscription_total_price() {
        let price_relevant_field = EventCustomField::new(
            0,
            String::from("Anzahl"),
            EventCustomFieldType::Number,
            None,
            None,
            true,
        );

        let event =
            new_event_with_custom_fields("25.0", "25.0", vec![price_relevant_field.clone()]);

        // base × 3 = 75.00
        let sub = EventSubscription::new(
            0,
            Utc::now(),
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            true,
            true,
            String::from("pay-1"),
            None,
            None,
            None,
            None,
            vec![String::from("3")],
        );
        assert_eq!(sub.total_price(&event), BigDecimal::from(75));

        // missing value -> base price
        let sub_missing = EventSubscription::new(
            0,
            Utc::now(),
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            true,
            true,
            String::from("pay-2"),
            None,
            None,
            None,
            None,
            Vec::new(),
        );
        assert_eq!(sub_missing.total_price(&event), BigDecimal::from(25));

        // no price-relevant field -> base price
        let event_no_pr = new_event("59.0", "69");
        let sub_no_pr = EventSubscription::new(
            0,
            Utc::now(),
            String::from("first_name"),
            String::from("last_name"),
            String::from("street"),
            String::from("city"),
            String::from("email"),
            None,
            true,
            true,
            String::from("pay-3"),
            None,
            None,
            None,
            None,
            vec![String::from("8")],
        );
        assert_eq!(
            sub_no_pr.total_price(&event_no_pr),
            BigDecimal::from_i8(59).unwrap()
        );
    }

    fn new_event(price_member: &str, price_non_member: &str) -> Event {
        new_event_with_custom_fields(price_member, price_non_member, Vec::new())
    }

    fn new_event_with_custom_fields(
        price_member: &str,
        price_non_member: &str,
        custom_fields: Vec<EventCustomField>,
    ) -> Event {
        Event::new(
            0,
            Utc::now(),
            None,
            EventType::Fitness,
            LifecycleStatus::Draft,
            String::from("name"),
            0,
            String::from("short_description"),
            String::from("description"),
            String::from("image"),
            true,
            Vec::new(),
            None,
            0,
            0,
            0,
            BigDecimal::from_str(price_member).unwrap(),
            BigDecimal::from_str(price_non_member).unwrap(),
            None,
            String::from("location"),
            String::from("booking_template"),
            None,
            None,
            None,
            false,
            true,
            custom_fields,
            PaymentMethod::BankTransfer,
        )
    }
}

#[cfg(test)]
mod additional_model_tests {
    use super::*;
    use bigdecimal::FromPrimitive;
    use pretty_assertions::assert_eq;

    #[test]
    fn test_membership_type_get_label() {
        assert_eq!(MembershipType::Fitness.get_label(), "Sparte Fitness");
        assert_eq!(
            MembershipType::Family.get_label(),
            "Familienbeitrag beliebige Kinder"
        );
        assert_eq!(
            MembershipType::AdultActive.get_label(),
            "Aktiver Erwachsener"
        );
        assert_eq!(
            MembershipType::AdultSuporting.get_label(),
            "Fördermitglied Erwachsener"
        );
        assert_eq!(
            MembershipType::AdultPremium.get_label(),
            "Premiummitglied Erwachsener"
        );
        assert_eq!(MembershipType::Youth.get_label(), "Kind, Jugendliche(r)");
        assert_eq!(MembershipType::Free.get_label(), "Beitragsfrei");
    }

    #[test]
    fn test_membership_type_get_department() {
        assert_eq!(MembershipType::Fitness.get_department(), "Fitness");
        assert_eq!(MembershipType::Family.get_department(), "Hauptverein");
        assert_eq!(MembershipType::AdultActive.get_department(), "Hauptverein");
        assert_eq!(
            MembershipType::AdultSuporting.get_department(),
            "Hauptverein"
        );
        assert_eq!(MembershipType::AdultPremium.get_department(), "Hauptverein");
        assert_eq!(MembershipType::Youth.get_department(), "Hauptverein");
        assert_eq!(MembershipType::Free.get_department(), "Hauptverein");
    }

    #[test]
    fn test_event_counter_is_booked_up() {
        // Unlimited (-1) should never be booked up
        let counter = EventCounter::new(0, -1, 10, 100, 5);
        assert!(!counter.is_booked_up());
        // Full: subscribers >= max and waiting_list >= max_waiting
        let counter = EventCounter::new(0, 10, 5, 10, 5);
        assert!(counter.is_booked_up());
        // Partial: subscribers full but waiting list not full
        let counter = EventCounter::new(0, 10, 5, 10, 3);
        assert!(!counter.is_booked_up());
        // Partial: waiting list full but subscribers not full
        let counter = EventCounter::new(0, 10, 5, 8, 5);
        assert!(!counter.is_booked_up());
        // Empty: no subscribers, empty waiting
        let counter = EventCounter::new(0, 10, 5, 0, 0);
        assert!(!counter.is_booked_up());
    }

    #[test]
    fn test_lifecycle_status_is_bookable() {
        assert!(!LifecycleStatus::Draft.is_bookable());
        assert!(LifecycleStatus::Review.is_bookable());
        assert!(LifecycleStatus::Published.is_bookable());
        assert!(LifecycleStatus::Running.is_bookable());
        assert!(!LifecycleStatus::Finished.is_bookable());
        assert!(!LifecycleStatus::Closed.is_bookable());
        assert!(!LifecycleStatus::Archived.is_bookable());
    }

    #[test]
    fn test_event_type_subject_prefix() {
        assert_eq!(EventType::Fitness.subject_prefix(), "[Fitness@SVE]");
        assert_eq!(EventType::Events.subject_prefix(), "[Events@SVE]");
    }

    #[test]
    fn test_event_type_from_str() {
        use std::str::FromStr;
        assert_eq!(EventType::from_str("Fitness").unwrap(), EventType::Fitness);
        assert_eq!(EventType::from_str("Events").unwrap(), EventType::Events);
        assert!(EventType::from_str("Other").is_err());
        assert!(EventType::from_str("fitness").is_err());
    }

    #[test]
    fn test_lifecycle_status_from_str() {
        use std::str::FromStr;
        assert_eq!(
            LifecycleStatus::from_str("draft").unwrap(),
            LifecycleStatus::Draft
        );
        assert_eq!(
            LifecycleStatus::from_str("Draft").unwrap(),
            LifecycleStatus::Draft
        );
        assert_eq!(
            LifecycleStatus::from_str("DRAFT").unwrap(),
            LifecycleStatus::Draft
        );
        assert_eq!(
            LifecycleStatus::from_str("review").unwrap(),
            LifecycleStatus::Review
        );
        assert_eq!(
            LifecycleStatus::from_str("published").unwrap(),
            LifecycleStatus::Published
        );
        assert_eq!(
            LifecycleStatus::from_str("running").unwrap(),
            LifecycleStatus::Running
        );
        assert_eq!(
            LifecycleStatus::from_str("finished").unwrap(),
            LifecycleStatus::Finished
        );
        assert_eq!(
            LifecycleStatus::from_str("closed").unwrap(),
            LifecycleStatus::Closed
        );
        assert_eq!(
            LifecycleStatus::from_str("archived").unwrap(),
            LifecycleStatus::Archived
        );
        assert!(LifecycleStatus::from_str("invalid").is_err());
    }

    #[test]
    fn test_news_topic_display_name_and_from_str() {
        assert_eq!(NewsTopic::General.display_name(), "Allgemein");
        assert_eq!(NewsTopic::Events.display_name(), "Events");
        assert_eq!(NewsTopic::Fitness.display_name(), "Fitness");
        assert_eq!(NewsTopic::from_str("General").unwrap(), NewsTopic::General);
        assert_eq!(NewsTopic::from_str("Events").unwrap(), NewsTopic::Events);
        assert_eq!(NewsTopic::from_str("Fitness").unwrap(), NewsTopic::Fitness);
        assert!(NewsTopic::from_str("Other").is_err());
    }

    #[test]
    fn test_to_euro_formatting() {
        use bigdecimal::FromPrimitive;
        use std::str::FromStr;
        let amount = BigDecimal::from_i8(59).unwrap();
        assert_eq!(amount.to_euro_without_symbol(), "59,00");
        assert_eq!(amount.to_euro(), "59,00 €");
        let amount = BigDecimal::from_str("5.99").unwrap();
        assert_eq!(amount.to_euro_without_symbol(), "5,99");
        let amount = BigDecimal::from_i8(0).unwrap();
        assert_eq!(amount.to_euro_without_symbol(), "0,00");
        let amount = BigDecimal::from_str("1234.56").unwrap();
        assert_eq!(amount.to_euro_without_symbol(), "1234,56");
    }

    #[test]
    fn test_from_euro_parsing() {
        use std::str::FromStr;
        let s = "59,00";
        let parsed: BigDecimal = s.parse_euro_without_symbol().unwrap();
        assert_eq!(parsed, BigDecimal::from_i8(59).unwrap());
        let s = "1.234,56";
        let parsed: BigDecimal = s.parse_euro_without_symbol().unwrap();
        assert_eq!(parsed, BigDecimal::from_str("1234.56").unwrap());
        let s = "100";
        let parsed: BigDecimal = s.parse_euro_without_symbol().unwrap();
        assert_eq!(parsed, BigDecimal::from_i8(100).unwrap());
    }
}

#[cfg(test)]
mod email_tests {
    use super::*;
    use crate::test_utils::mock_email_gateway;

    fn make_email(
        content: &str,
        html_content: Option<&str>,
        attachments: Option<Vec<EmailAttachment>>,
        bcc: Option<&str>,
    ) -> Email {
        let mut email = Email::new(
            MessageType::General,
            "to@example.com".to_string(),
            "Subject".to_string(),
            content.to_string(),
            attachments,
        );
        if let Some(html) = html_content {
            email = email.with_html(html.to_string());
        }
        if let Some(bcc_addr) = bcc {
            email = email.with_bcc(bcc_addr.to_string());
        }
        email
    }

    fn sample_attachment() -> EmailAttachment {
        EmailAttachment {
            name: "test.pdf".to_string(),
            mime_type: "application/pdf".to_string(),
            data: STANDARD.encode(b"fake-pdf-bytes"),
        }
    }

    #[test]
    fn plain_only() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email("Hello world", None, None, None);
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let formatted = String::from_utf8(msg.formatted()).unwrap();
        assert!(
            formatted.contains("Content-Type: text/plain"),
            "got: {formatted}"
        );
        assert!(
            !formatted.contains("multipart/"),
            "should not be multipart, got: {formatted}"
        );
    }

    #[test]
    fn alternative_plain_and_html_no_attachments() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email("Hello plain", Some("<p>Hello HTML</p>"), None, None);
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let formatted = String::from_utf8(msg.formatted()).unwrap();
        assert!(
            formatted.contains("Content-Type: multipart/alternative"),
            "got: {formatted}"
        );
        assert!(formatted.contains("text/plain"), "got: {formatted}");
        assert!(formatted.contains("text/html"), "got: {formatted}");
    }

    #[test]
    fn mixed_plain_and_attachments_no_html() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email("Hello plain", None, Some(vec![sample_attachment()]), None);
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let formatted = String::from_utf8(msg.formatted()).unwrap();
        assert!(
            formatted.contains("Content-Type: multipart/mixed"),
            "got: {formatted}"
        );
        assert!(formatted.contains("text/plain"), "got: {formatted}");
        assert!(formatted.contains("test.pdf"), "got: {formatted}");
    }

    #[test]
    fn nested_mixed_alternative_inside_mixed_with_attachments() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email(
            "Hello plain",
            Some("<p>Hello HTML</p>"),
            Some(vec![sample_attachment()]),
            None,
        );
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let formatted = String::from_utf8(msg.formatted()).unwrap();
        assert!(
            formatted.contains("Content-Type: multipart/mixed"),
            "outer should be mixed, got: {formatted}"
        );
        assert!(
            formatted.contains("Content-Type: multipart/alternative"),
            "inner should be alternative, got: {formatted}"
        );
        assert!(formatted.contains("text/plain"), "got: {formatted}");
        assert!(formatted.contains("text/html"), "got: {formatted}");
        assert!(formatted.contains("test.pdf"), "got: {formatted}");
    }

    #[test]
    fn bcc_included_when_set() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email("Hello", None, None, Some("bcc@example.com"));
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let envelope_recipients = msg.envelope().to();
        let addresses: Vec<String> = envelope_recipients.iter().map(|a| a.to_string()).collect();
        assert!(
            addresses.contains(&"bcc@example.com".to_string()),
            "envelope should include BCC, got: {addresses:?}"
        );
    }

    #[test]
    fn bcc_omitted_when_none() {
        let (gw, _) = mock_email_gateway(vec![(EmailType::Info, "from@example.com")]);
        let email = make_email("Hello", None, None, None);
        let msg = email
            .into_message(
                &EmailAccount::new_for_test(EmailType::Info, "from@example.com"),
                &gw,
            )
            .unwrap();
        let envelope_recipients = msg.envelope().to();
        let addresses: Vec<String> = envelope_recipients.iter().map(|a| a.to_string()).collect();
        assert!(
            !addresses.contains(&"bcc@example.com".to_string()),
            "envelope should NOT include BCC when absent, got: {addresses:?}"
        );
        assert!(
            addresses.contains(&"to@example.com".to_string()),
            "envelope should include To, got: {addresses:?}"
        );
    }

    #[test]
    fn test_get_dfb_due() {
        assert_eq!(MembershipType::Fitness.get_dfb_due(), "Sparte Fitness Jahr");
        assert_eq!(
            MembershipType::Family.get_dfb_due(),
            "Familienbeitrag beliebige Kinder Jahr"
        );
        assert_eq!(
            MembershipType::AdultActive.get_dfb_due(),
            "Aktiver Erwachsener Jahr"
        );
        assert_eq!(
            MembershipType::AdultSuporting.get_dfb_due(),
            "Fördermitglied Erwachsener Jahr"
        );
        assert_eq!(
            MembershipType::AdultPremium.get_dfb_due(),
            "Premiummitglied Erwachsener Jahr"
        );
        assert_eq!(
            MembershipType::Youth.get_dfb_due(),
            "Kind, Jugendliche(r) Jahr"
        );
        assert_eq!(MembershipType::Free.get_dfb_due(), "Beitragsfrei Jahr");
    }

    #[test]
    fn test_get_dvh_membership_type() {
        assert_eq!(
            MembershipType::AdultSuporting.get_dvh_membership_type(),
            "Passive"
        );
        for membership_type in [
            MembershipType::Fitness,
            MembershipType::Family,
            MembershipType::AdultActive,
            MembershipType::AdultPremium,
            MembershipType::Youth,
            MembershipType::Free,
        ] {
            assert_eq!(membership_type.get_dvh_membership_type(), "Active");
        }
    }
}
