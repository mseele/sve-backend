use crate::error::ConflictError;
use crate::models::{
    Event, EventCounter, EventCustomField, EventCustomFieldType, EventId, EventSubscription,
    EventType, LifecycleStatus, PartialEvent, PaymentMethod,
};
use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, Utc};
use itertools::Itertools;
use sqlx::{
    PgConnection, PgPool, Postgres, QueryBuilder, Row, postgres::PgRow, query,
    query_builder::Separated,
};
use std::collections::HashMap;

pub(crate) async fn get_events(
    pool: &PgPool,
    sort: bool,
    lifecycle_status: Option<Vec<LifecycleStatus>>,
    subscribers: bool,
    manager_recipients: bool,
) -> Result<Vec<Event>> {
    let mut conn = pool.acquire().await?;

    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        r#"
SELECT
    e.id,
    e.created,
    e.closed,
    e.event_type,
    e.lifecycle_status,
    e.name,
    e.sort_index,
    e.short_description,
    e.description,
    e.image,
    e.light,
    e.custom_date,
    e.duration_in_minutes,
    e.max_subscribers,
    e.max_waiting_list,
    e.price_member,
    e.price_non_member,
    e.cost_per_date,
    e.location,
    e.booking_template,
    e.payment_account,
    e.alt_booking_button_text,
    e.alt_email_address,
    e.external_operator,
    e.reminder_enabled,
    e.payment_method AS payment_method,
    vev.subscribers,
    vev.waiting_list
FROM
    events e,
    v_event_counters vev
WHERE
    e.id = vev.id"#,
    );
    if let Some(lifecycle_status) = &lifecycle_status {
        query_builder.push(
            r#"
 AND e.lifecycle_status IN("#,
        );
        let mut separated = query_builder.separated(", ");
        for value in lifecycle_status.iter() {
            separated.push_bind(value);
        }
        query_builder.push(
            r#")
    "#,
        );
    } else {
        query_builder.push(
            r#"
 AND e.lifecycle_status != "#,
        );
        query_builder.push_bind(LifecycleStatus::Archived);
    }

    query_builder.push(
        r#"
ORDER BY
    e.sort_index,
    e.created"#,
    );

    let mut result = Vec::new();
    for row in query_builder.build().fetch_all(&mut *conn).await? {
        let subscribers: i64 = row.try_get("subscribers")?;
        let waiting_list: i64 = row.try_get("waiting_list")?;

        result.push((
            map_event(&row)?,
            // try_into is needed to convert the i64 into a i16
            EventCounter::new(
                row.try_get("id")?,
                row.try_get("max_subscribers")?,
                row.try_get("max_waiting_list")?,
                subscribers.try_into()?,
                waiting_list.try_into()?,
            ),
        ));
    }

    let mut iter = result.into_iter();
    let mut events: Vec<Event>;
    if sort {
        iter = iter.sorted_by(|(a, ca), (b, cb)| {
            let is_a_booked_up = ca.is_booked_up();
            let is_b_booked_up = cb.is_booked_up();
            if is_a_booked_up == is_b_booked_up {
                return a.sort_index.cmp(&b.sort_index);
            }
            is_a_booked_up.cmp(&is_b_booked_up)
        })
    }
    events = iter.map(|(event, _)| event).collect();

    if !events.is_empty() {
        insert_event_dates(&mut conn, &mut events).await?;
        insert_event_custom_fields(&mut conn, &mut events).await?;
        if subscribers {
            insert_event_subscribers(&mut conn, &mut events).await?;
        }
        if manager_recipients {
            insert_event_manager_recipients(&mut conn, &mut events).await?;
        }
    }

    Ok(events)
}

pub(crate) async fn get_event(
    pool: &PgPool,
    id: &EventId,
    subscribers: bool,
) -> Result<Option<Event>> {
    let mut conn = pool.acquire().await?;
    fetch_event(&mut conn, id, subscribers).await
}

/// Fetch a single event by the given event id.
/// Subscribers will be attached to the event if `subscribers` is true.
pub(crate) async fn fetch_event(
    conn: &mut PgConnection,
    id: &EventId,
    subscribers: bool,
) -> Result<Option<Event>> {
    Ok(fetch_events(conn, vec![*id], subscribers).await?.pop())
}

/// Fetch a list of events by the given event id's.
/// Subscribers will be attached to the events if `subscribers` is `true`.
async fn fetch_events(
    conn: &mut PgConnection,
    ids: Vec<EventId>,
    subscribers: bool,
) -> Result<Vec<Event>> {
    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        r#"
SELECT
    e.id,
    e.created,
    e.closed,
    e.event_type,
    e.lifecycle_status,
    e.name,
    e.sort_index,
    e.short_description,
    e.description,
    e.image,
    e.light,
    e.custom_date,
    e.duration_in_minutes,
    e.max_subscribers,
    e.max_waiting_list,
    e.price_member,
    e.price_non_member,
    e.cost_per_date,
    e.location,
    e.booking_template,
    e.payment_account,
    e.alt_booking_button_text,
    e.alt_email_address,
    e.external_operator,
    e.reminder_enabled,
    e.payment_method AS payment_method
FROM
    events e
WHERE
    e.id IN("#,
    );
    let mut separated = query_builder.separated(", ");
    for value in ids.iter() {
        separated.push_bind(value.get_ref());
    }
    query_builder.push(r#")"#);

    let mut events = Vec::new();
    for row in query_builder.build().fetch_all(&mut *conn).await? {
        events.push(map_event(&row)?);
    }

    if !events.is_empty() {
        insert_event_dates(conn, &mut events).await?;
        insert_event_custom_fields(conn, &mut events).await?;
        if subscribers {
            insert_event_subscribers(conn, &mut events).await?;
        }
    }

    Ok(events)
}

async fn insert_event_dates(conn: &mut PgConnection, events: &mut [Event]) -> Result<()> {
    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        r#"
SELECT
    e.event_id,
    e.date
FROM
    event_dates e
WHERE
    e.event_id IN ("#,
    );
    let mut separated = query_builder.separated(", ");
    for event in events.iter() {
        separated.push_bind(event.id.get_ref());
    }
    separated.push_unseparated(
        r#")
ORDER BY
    e.event_id,
    e.date"#,
    );

    let mut result = HashMap::new();
    for row in query_builder.build().fetch_all(conn).await? {
        let id: i32 = row.try_get("event_id")?;
        let date: DateTime<Utc> = row.try_get("date")?;
        result.entry(id).or_insert_with(Vec::new).push(date);
    }

    for event in events.iter_mut() {
        if let Some(dates) = result.remove(event.id.get_ref()) {
            event.dates = dates;
        }
    }

    Ok(())
}

async fn insert_event_custom_fields(conn: &mut PgConnection, events: &mut [Event]) -> Result<()> {
    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        r#"
SELECT
    e.id AS event_id,
	ecf.id,
	ecf.name,
	ecf.type,
	ecf.min_value,
	ecf.max_value,
	ecf.price_relevant
FROM
	events e
LEFT JOIN event_custom_fields ecf ON
	ecf.id = ANY(ARRAY[e.custom_field_1,
	e.custom_field_2,
	e.custom_field_3,
	e.custom_field_4])
WHERE
    e.id IN ("#,
    );
    let mut separated = query_builder.separated(", ");
    for event in events.iter() {
        separated.push_bind(event.id.get_ref());
    }
    separated.push_unseparated(
        r#")
	AND ecf.id IS NOT NULL
ORDER BY
    e.id,
    array_position(ARRAY[e.custom_field_1,
    e.custom_field_2,
    e.custom_field_3,
    e.custom_field_4], ecf.id)"#,
    );

    let mut result = HashMap::new();
    for row in query_builder.build().fetch_all(conn).await? {
        let id: i32 = row.try_get("event_id")?;
        result
            .entry(id)
            .or_insert_with(Vec::new)
            .push(EventCustomField::new(
                row.try_get("id")?,
                row.try_get("name")?,
                row.try_get("type")?,
                row.try_get("min_value")?,
                row.try_get("max_value")?,
                row.try_get("price_relevant")?,
            ));
    }

    for event in events.iter_mut() {
        if let Some(custom_fields) = result.remove(event.id.get_ref()) {
            event.custom_fields = custom_fields;
        } else {
            event.custom_fields = Default::default();
        }
    }

    Ok(())
}

async fn insert_event_subscribers(conn: &mut PgConnection, events: &mut [Event]) -> Result<()> {
    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        r#"
SELECT
    v.event_id,
    v.id,
    v.created,
    v.first_name,
    v.last_name,
    v.street,
    v.city,
    v.email,
    v.phone,
    v.enrolled,
    v.member,
    v.payment_id,
    v.payment_confirmed_at,
    v.sepa_exported_at,
    v.iban,
    v.comment,
    v.custom_value_1,
    v.custom_value_2,
    v.custom_value_3,
    v.custom_value_4
FROM
    v_event_bookings v
WHERE
    v.event_id IN ("#,
    );
    let mut separated = query_builder.separated(", ");
    for event in events.iter() {
        separated.push_bind(event.id.get_ref());
    }
    separated.push_unseparated(
        r#")
    AND v.canceled IS NULL
ORDER BY
    v.event_id,
    v.enrolled DESC,
    v.created"#,
    );

    let mut result = HashMap::new();
    for row in query_builder.build().fetch_all(conn).await? {
        let id: i32 = row.try_get("event_id")?;
        result
            .entry(id)
            .or_insert_with(Vec::new)
            .push(EventSubscription::new(
                row.try_get("id")?,
                row.try_get("created")?,
                row.try_get("first_name")?,
                row.try_get("last_name")?,
                row.try_get("street")?,
                row.try_get("city")?,
                row.try_get("email")?,
                row.try_get("phone")?,
                row.try_get("enrolled")?,
                row.try_get("member")?,
                row.try_get("payment_id")?,
                row.try_get("payment_confirmed_at")?,
                row.try_get("sepa_exported_at")?,
                row.try_get("iban")?,
                row.try_get("comment")?,
                vec![
                    row.try_get::<Option<String>, _>("custom_value_1")?,
                    row.try_get::<Option<String>, _>("custom_value_2")?,
                    row.try_get::<Option<String>, _>("custom_value_3")?,
                    row.try_get::<Option<String>, _>("custom_value_4")?,
                ]
                .into_iter()
                .flatten()
                .collect(),
            ));
    }

    for event in events.iter_mut() {
        if let Some(subscribers) = result.remove(event.id.get_ref()) {
            event.subscribers = Some(subscribers);
        } else {
            event.subscribers = Some(Default::default());
        }
    }

    Ok(())
}

async fn insert_event_manager_recipients(
    conn: &mut PgConnection,
    events: &mut [Event],
) -> Result<()> {
    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT event_id, email FROM event_manager_recipients WHERE event_id IN (",
    );
    let mut separated = query_builder.separated(", ");
    for event in events.iter() {
        separated.push_bind(event.id.get_ref());
    }
    separated.push_unseparated(") ORDER BY event_id, position");

    let mut result: HashMap<i32, Vec<String>> = HashMap::new();
    for row in query_builder.build().fetch_all(conn).await? {
        let id: i32 = row.try_get("event_id")?;
        let email: String = row.try_get("email")?;
        result.entry(id).or_default().push(email);
    }

    for event in events {
        event.manager_recipients = Some(result.remove(event.id.get_ref()).unwrap_or_default());
    }

    Ok(())
}

pub(crate) async fn write_event(
    pool: &PgPool,
    partial_event: PartialEvent,
) -> Result<(Event, Option<Vec<DateTime<Utc>>>)> {
    if let Some(custom_fields) = &partial_event.custom_fields
        && custom_fields.iter().filter(|cf| cf.price_relevant).count() > 1
    {
        bail!("At most one price-relevant custom field is allowed per event");
    }

    match partial_event.id {
        Some(id) => update_event(pool, &id, partial_event).await,
        None => Ok((save_new_event(pool, partial_event).await?, None)),
    }
}

async fn update_event(
    pool: &PgPool,
    id: &EventId,
    partial_event: PartialEvent,
) -> Result<(Event, Option<Vec<DateTime<Utc>>>)> {
    let mut tx = pool.begin().await?;
    let manager_recipients = partial_event.manager_recipients.clone();

    if let Some(new_method) = &partial_event.payment_method {
        let row = query!(
            r#"
            SELECT
                payment_method AS "payment_method: PaymentMethod",
                EXISTS(SELECT 1 FROM event_bookings WHERE event_id = $1) AS has_bookings
            FROM events
            WHERE id = $1
            "#,
            id.get_ref()
        )
        .fetch_optional(&mut *tx)
        .await?;

        match row {
            Some(row) => {
                if row.has_bookings.unwrap_or(false) && new_method != &row.payment_method {
                    return Err(ConflictError::new(
                        "Cannot change payment_method after bookings exist",
                    )
                    .into());
                }
            }
            None => bail!("Error fetching event with id '{}'", id),
        }
    }

    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new("UPDATE events SET ");
    let mut update_is_needed = false;
    let mut separated = query_builder.separated(", ");
    update_is_needed |= push_bind(&mut separated, "CLOSED", partial_event.closed);
    update_is_needed |= push_bind(&mut separated, "EVENT_TYPE", partial_event.event_type);
    update_is_needed |= push_bind(
        &mut separated,
        "LIFECYCLE_STATUS",
        partial_event.lifecycle_status,
    );
    update_is_needed |= push_bind(&mut separated, "NAME", partial_event.name);
    update_is_needed |= push_bind(&mut separated, "SORT_INDEX", partial_event.sort_index);
    update_is_needed |= push_bind(
        &mut separated,
        "SHORT_DESCRIPTION",
        partial_event.short_description,
    );
    update_is_needed |= push_bind(&mut separated, "DESCRIPTION", partial_event.description);
    update_is_needed |= push_bind(&mut separated, "IMAGE", partial_event.image);
    update_is_needed |= push_bind(&mut separated, "LIGHT", partial_event.light);
    update_is_needed |= push_bind(&mut separated, "CUSTOM_DATE", partial_event.custom_date);
    update_is_needed |= push_bind(
        &mut separated,
        "DURATION_IN_MINUTES",
        partial_event.duration_in_minutes,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "MAX_SUBSCRIBERS",
        partial_event.max_subscribers,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "MAX_WAITING_LIST",
        partial_event.max_waiting_list,
    );
    update_is_needed |= push_bind(&mut separated, "PRICE_MEMBER", partial_event.price_member);
    update_is_needed |= push_bind(
        &mut separated,
        "PRICE_NON_MEMBER",
        partial_event.price_non_member,
    );
    update_is_needed |= push_bind(&mut separated, "COST_PER_DATE", partial_event.cost_per_date);
    update_is_needed |= push_bind(&mut separated, "LOCATION", partial_event.location);
    update_is_needed |= push_bind(
        &mut separated,
        "BOOKING_TEMPLATE",
        partial_event.booking_template,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "PAYMENT_ACCOUNT",
        partial_event.payment_account,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "ALT_BOOKING_BUTTON_TEXT",
        partial_event.alt_booking_button_text,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "ALT_EMAIL_ADDRESS",
        partial_event.alt_email_address,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "EXTERNAL_OPERATOR",
        partial_event.external_operator,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "REMINDER_ENABLED",
        partial_event.reminder_enabled,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "PAYMENT_METHOD",
        partial_event.payment_method,
    );
    update_is_needed |= push_bind(
        &mut separated,
        "CUSTOM_FIELD_1",
        partial_event
            .custom_fields
            .as_ref()
            .map(|fields| fields.first().map(|value| value.id)),
    );
    update_is_needed |= push_bind(
        &mut separated,
        "CUSTOM_FIELD_2",
        partial_event
            .custom_fields
            .as_ref()
            .map(|fields| fields.get(1).map(|value| value.id)),
    );
    update_is_needed |= push_bind(
        &mut separated,
        "CUSTOM_FIELD_3",
        partial_event
            .custom_fields
            .as_ref()
            .map(|fields| fields.get(2).map(|value| value.id)),
    );
    update_is_needed |= push_bind(
        &mut separated,
        "CUSTOM_FIELD_4",
        partial_event
            .custom_fields
            .as_ref()
            .map(|fields| fields.get(3).map(|value| value.id)),
    );

    // add closed date if lifecycle status should be updated to closed
    // and no closed date is defined
    let mut event_has_been_closed = false;
    if matches!(
        partial_event.lifecycle_status,
        Some(LifecycleStatus::Closed)
    ) && partial_event.closed.is_none()
    {
        event_has_been_closed = true;
        update_is_needed |= push_bind(&mut separated, "CLOSED", Some(Utc::now()));
    }

    if update_is_needed {
        query_builder.push(" WHERE id = ");
        query_builder.push_bind(id.get_ref());

        query_builder.build().execute(&mut *tx).await?;
    }

    let mut removed_dates = None;

    if let Some(new_dates) = partial_event.dates {
        let current_dates = get_event_dates(&mut tx, id).await?;
        if current_dates != new_dates {
            removed_dates = Some(
                current_dates
                    .into_iter()
                    .filter(|date| !new_dates.contains(date))
                    .collect::<Vec<_>>(),
            );
            delete_event_dates(&mut tx, id).await?;
            save_event_dates(&mut tx, id, new_dates).await?;
        }
    }

    if let Some(manager_recipients) = &manager_recipients {
        save_event_manager_recipients(&mut tx, id, manager_recipients.clone()).await?;
    }

    // archive events if the event has been closed
    if event_has_been_closed {
        archive_events(&mut tx).await?;
    }

    let event = fetch_event(&mut tx, id, false)
        .await?
        .ok_or_else(|| anyhow!("Error fetching event with id '{}'", id))?;

    let mut event = event;
    if let Some(manager_recipients) = manager_recipients {
        event.manager_recipients = Some(manager_recipients);
    }

    tx.commit().await?;

    Ok((event, removed_dates))
}

fn push_bind<'gb, T>(
    separated: &mut Separated<'gb, Postgres, &str>,
    key: &str,
    value: Option<T>,
) -> bool
where
    T: 'gb + sqlx::Encode<'gb, Postgres> + Send + sqlx::Type<Postgres>,
{
    match value {
        Some(v) => {
            separated
                .push(key)
                .push_unseparated(" = ")
                .push_bind_unseparated(v);
            true
        }
        None => false,
    }
}

async fn save_new_event(pool: &PgPool, partial_event: PartialEvent) -> Result<Event> {
    let manager_recipients = partial_event.manager_recipients.clone();
    let closed = partial_event.closed;
    let event_type = partial_event
        .event_type
        .ok_or_else(|| anyhow!("Attribute 'event_type' is missing"))?;
    let lifecycle_status = partial_event
        .lifecycle_status
        .ok_or_else(|| anyhow!("Attribute 'lifecycle_status' is missing"))?;
    let name = partial_event
        .name
        .ok_or_else(|| anyhow!("Attribute 'name' is missing"))?;
    let sort_index = partial_event
        .sort_index
        .ok_or_else(|| anyhow!("Attribute 'sort_index' is missing"))?;
    let short_description = partial_event
        .short_description
        .ok_or_else(|| anyhow!("Attribute 'short_description' is missing"))?;
    let description = partial_event
        .description
        .ok_or_else(|| anyhow!("Attribute 'description' is missing"))?;
    let image = partial_event
        .image
        .ok_or_else(|| anyhow!("Attribute 'image' is missing"))?;
    let light = partial_event
        .light
        .ok_or_else(|| anyhow!("Attribute 'light' is missing"))?;
    let dates = match partial_event.custom_date {
        Some(_) => Vec::new(),
        None => partial_event
            .dates
            .ok_or_else(|| anyhow!("Attribute 'dates' is missing"))?,
    };
    let custom_date = partial_event.custom_date;
    let duration_in_minutes = partial_event
        .duration_in_minutes
        .ok_or_else(|| anyhow!("Attribute 'duration_in_minutes' is missing"))?;
    let max_subscribers = partial_event
        .max_subscribers
        .ok_or_else(|| anyhow!("Attribute 'max_subscribers' is missing"))?;
    let max_waiting_list = partial_event
        .max_waiting_list
        .ok_or_else(|| anyhow!("Attribute 'max_waiting_list' is missing"))?;
    let price_member = partial_event
        .price_member
        .ok_or_else(|| anyhow!("Attribute 'price_member' is missing"))?;
    let price_non_member = partial_event
        .price_non_member
        .ok_or_else(|| anyhow!("Attribute 'price_non_member' is missing"))?;
    let cost_per_date = partial_event.cost_per_date;
    let location = partial_event
        .location
        .ok_or_else(|| anyhow!("Attribute 'location' is missing"))?;
    let booking_template = partial_event
        .booking_template
        .ok_or_else(|| anyhow!("Attribute 'booking_template' is missing"))?;
    let payment_account = partial_event
        .payment_account
        .ok_or_else(|| anyhow!("Attribute 'payment_account' is missing"))?;
    let alt_booking_button_text = partial_event.alt_booking_button_text;
    let alt_email_address = partial_event.alt_email_address;
    let external_operator = partial_event
        .external_operator
        .ok_or_else(|| anyhow!("Attribute 'external_operator' is missing"))?;
    let reminder_enabled = partial_event.reminder_enabled.unwrap_or(true);
    let payment_method = partial_event
        .payment_method
        .unwrap_or(PaymentMethod::BankTransfer);
    let (custom_field_1, custom_field_2, custom_field_3, custom_field_4) =
        match partial_event.custom_fields {
            Some(custom_fields) => (
                custom_fields.first().map(|value| value.id),
                custom_fields.get(1).map(|value| value.id),
                custom_fields.get(2).map(|value| value.id),
                custom_fields.get(3).map(|value| value.id),
            ),
            None => (None, None, None, None),
        };

    let mut tx = pool.begin().await?;

    let mut new_event: Event = query!(
        r#"
INSERT INTO events (closed, event_type, lifecycle_status, name, sort_index, short_description, description, image, light, custom_date, duration_in_minutes, max_subscribers, max_waiting_list, price_member, price_non_member, cost_per_date, location, booking_template, payment_account, alt_booking_button_text, alt_email_address, external_operator, reminder_enabled, custom_field_1, custom_field_2, custom_field_3, custom_field_4, payment_method)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28)
RETURNING id, created, closed, event_type AS "event_type: EventType", lifecycle_status AS "lifecycle_status: LifecycleStatus", name, sort_index, short_description, description, image, light, custom_date, duration_in_minutes, max_subscribers, max_waiting_list, price_member, price_non_member, cost_per_date, location, booking_template, payment_account, alt_booking_button_text, alt_email_address, external_operator, reminder_enabled, payment_method AS "payment_method: PaymentMethod""#,
        closed,
        event_type as EventType,
        lifecycle_status as LifecycleStatus,
        name,
        sort_index,
        short_description,
        description,
        image,
        light,
        custom_date,
        duration_in_minutes,
        max_subscribers,
        max_waiting_list,
        price_member,
        price_non_member,
        cost_per_date,
        location,
        booking_template,
        payment_account,
        alt_booking_button_text,
        alt_email_address,
        external_operator,
        reminder_enabled,
        custom_field_1,
        custom_field_2,
        custom_field_3,
        custom_field_4,
        payment_method as PaymentMethod,
    )
    .map(|row| {
        Event::new(
            row.id,
            row.created,
            row.closed,
            row.event_type,
            row.lifecycle_status,
            row.name,
            row.sort_index,
            row.short_description,
            row.description,
            row.image,
            row.light,
            Vec::new(),
            row.custom_date,
            row.duration_in_minutes,
            row.max_subscribers,
            row.max_waiting_list,
            row.price_member,
            row.price_non_member,
            row.cost_per_date,
            row.location,
            row.booking_template,
            row.payment_account,
            row.alt_booking_button_text,
            row.alt_email_address,
            row.external_operator,
            row.reminder_enabled,
            Vec::new(),
            row.payment_method,
        )
    })
    .fetch_one(&mut *tx)
    .await?;

    new_event.dates = save_event_dates(&mut tx, &new_event.id, dates).await?;
    new_event.custom_fields = get_event_custom_fields(&mut tx, &new_event.id).await?;

    if let Some(manager_recipients) = manager_recipients {
        save_event_manager_recipients(&mut tx, &new_event.id, manager_recipients.clone()).await?;
        new_event.manager_recipients = Some(manager_recipients);
    }

    tx.commit().await?;

    Ok(new_event)
}

async fn get_event_dates(
    conn: &mut PgConnection,
    event_id: &EventId,
) -> Result<Vec<DateTime<Utc>>> {
    let result = query!(
        r#"
SELECT
    e.date
FROM
    event_dates e
WHERE
    e.event_id = $1"#,
        event_id.get_ref()
    )
    .map(|row| row.date)
    .fetch_all(conn)
    .await?;

    Ok(result)
}

async fn delete_event_dates(conn: &mut PgConnection, event_id: &EventId) -> Result<()> {
    query!(
        r#"DELETE FROM event_dates WHERE event_id = $1"#,
        event_id.get_ref()
    )
    .execute(conn)
    .await?;

    Ok(())
}

async fn save_event_dates(
    conn: &mut PgConnection,
    event_id: &EventId,
    dates: Vec<DateTime<Utc>>,
) -> Result<Vec<DateTime<Utc>>> {
    let ids = vec![event_id.into_inner(); dates.len()];
    query!(
        r#"INSERT INTO event_dates (event_id, date) SELECT * FROM UNNEST ($1::int4[], $2::timestamptz[])"#,
        &ids,
        &dates
    )
    .execute(conn)
    .await?;

    Ok(dates)
}

async fn save_event_manager_recipients(
    conn: &mut PgConnection,
    event_id: &EventId,
    manager_recipients: Vec<String>,
) -> Result<()> {
    sqlx::query!(
        "DELETE FROM event_manager_recipients WHERE event_id = $1",
        event_id.get_ref()
    )
    .execute(&mut *conn)
    .await?;

    if !manager_recipients.is_empty() {
        let mut query_builder: QueryBuilder<Postgres> =
            QueryBuilder::new("INSERT INTO event_manager_recipients (event_id, position, email) ");
        query_builder.push_values(
            manager_recipients.iter().enumerate(),
            |mut row, (position, email)| {
                row.push_bind(event_id.get_ref())
                    .push_bind(position as i32)
                    .push_bind(email);
            },
        );
        query_builder.build().execute(&mut *conn).await?;
    }

    Ok(())
}

async fn get_event_custom_fields(
    conn: &mut PgConnection,
    event_id: &EventId,
) -> Result<Vec<EventCustomField>> {
    let custom_fields = query!(
        r#"
SELECT
	ecf.id,
	ecf.name,
	ecf.type AS "cf_type: EventCustomFieldType",
	ecf.min_value,
	ecf.max_value,
	ecf.price_relevant
FROM
	events e
LEFT JOIN event_custom_fields ecf ON
	ecf.id = any(array[e.custom_field_1,
	e.custom_field_2,
	e.custom_field_3,
	e.custom_field_4])
WHERE
	e.id = $1
    AND ecf.id IS NOT NULL
ORDER BY
	array_position(ARRAY[e.custom_field_1,
	e.custom_field_2,
	e.custom_field_3,
	e.custom_field_4], ecf.id)"#,
        event_id.get_ref()
    )
    .map(|row| {
        EventCustomField::new(
            row.id,
            row.name,
            row.cf_type,
            row.min_value,
            row.max_value,
            row.price_relevant,
        )
    })
    .fetch_all(conn)
    .await?;

    Ok(custom_fields)
}

pub(crate) async fn delete_event(pool: &PgPool, id: EventId) -> Result<()> {
    let mut tx = pool.begin().await?;

    let lifecycle_status: Option<LifecycleStatus> = query!(
        r#"SELECT e.lifecycle_status AS "lifecycle_status: LifecycleStatus" FROM events e WHERE e.id = $1"#,
        id.get_ref()
    )
    .map(|row| row.lifecycle_status)
    .fetch_optional(&mut *tx)
    .await?;

    let lifecycle_status = lifecycle_status
        .ok_or_else(|| anyhow!("Event with id {} has not been found in the database.", id))?;

    if !matches!(lifecycle_status, LifecycleStatus::Draft) {
        bail!(
            "Cannot delete event {} with lifecycle status {:?}",
            id,
            lifecycle_status
        )
    }

    delete_event_dates(&mut tx, &id).await?;

    query!(r#"DELETE FROM events e WHERE e.id = $1"#, id.get_ref())
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    Ok(())
}

/// archive all duplicate (events with the same name) closed events
/// to only have one event with the same name in status closed
async fn archive_events(conn: &mut PgConnection) -> Result<()> {
    query!(
        r#"UPDATE
	events e
SET
	lifecycle_status = 'Archived'
WHERE
	e."lifecycle_status" = 'Closed'
	AND e.name IN (
	SELECT
		name
	FROM
		events en
	WHERE
		en."lifecycle_status" = 'Closed'
	GROUP BY
		en.name
	HAVING
		COUNT(*) > 1
)
	AND e.closed < (
	SELECT
		MAX(closed)
	FROM
		events ec
	WHERE
		ec.name = e.name
)"#
    )
    .execute(conn)
    .await?;

    Ok(())
}

/// return a list of events who starts next week
/// and had no reminder email sent until now
pub(crate) async fn get_reminder_events(pool: &PgPool) -> Result<Vec<Event>> {
    let mut conn = pool.acquire().await?;

    let event_ids: Vec<EventId> = query!(
        r#"
SELECT
	e.id
FROM
	events e
INNER JOIN (
	SELECT
		ied.event_id,
		MIN(ied.date) as date
	FROM
		event_dates ied
	GROUP BY
		ied.event_id) ed ON
	e.id = ed.event_id
WHERE
	e.reminder_sent IS NULL
	AND e.reminder_enabled
	AND e.lifecycle_status IN('Review', 'Published', 'Running')
	AND ed.date >= (CURRENT_DATE + INTERVAL '1' DAY)
	AND ed.date <= (CURRENT_DATE + INTERVAL '6' DAY)
	AND EXISTS (
	SELECT
		*
	FROM
		event_bookings eb
	WHERE
		e.id = eb.event_id
		AND eb.enrolled IS TRUE
		AND eb.canceled IS NULL)"#
    )
    .map(|row| row.id.into())
    .fetch_all(&mut *conn)
    .await?;

    let events = if !event_ids.is_empty() {
        fetch_events(&mut conn, event_ids, true).await?
    } else {
        vec![]
    };

    Ok(events)
}

/// mark the given event that the reminder email has been sent
/// (to avoid duplicate sending of reminder emails)
pub(crate) async fn mark_as_reminder_sent(pool: &PgPool, event_id: &EventId) -> Result<()> {
    query!(
        r#"
UPDATE
    events
SET
    reminder_sent = NOW()
WHERE
    id = $1"#,
        event_id.get_ref(),
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// Return eligible events of either type whose earliest structured date is on
/// the target Europe/Berlin calendar date and has not been reminded for this
/// lead time.
pub(crate) async fn get_manager_reminder_events(
    pool: &PgPool,
    target_date: NaiveDate,
    lead_days: i32,
) -> Result<Vec<Event>> {
    let mut conn = pool.acquire().await?;
    let event_ids: Vec<EventId> = sqlx::query_scalar!(
        r#"
SELECT e.id
FROM events e
INNER JOIN (
    SELECT event_id, MIN(date) AS date
    FROM event_dates
    GROUP BY event_id
) earliest_date ON earliest_date.event_id = e.id
WHERE e.lifecycle_status IN ('Review', 'Published', 'Running')
    AND (earliest_date.date AT TIME ZONE 'Europe/Berlin')::date = $1
    AND EXISTS (
        SELECT 1
        FROM event_manager_recipients emr
        WHERE emr.event_id = e.id
    )
    AND NOT EXISTS (
        SELECT 1
        FROM event_manager_reminder_sends sent
        WHERE sent.event_id = e.id
            AND sent.lead_days = $2
    )
ORDER BY e.id"#,
        target_date,
        lead_days
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(Into::into)
    .collect();

    if event_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut events = fetch_events(&mut conn, event_ids, true).await?;
    insert_event_manager_recipients(&mut conn, &mut events).await?;
    Ok(events)
}

/// Record successful manager reminder delivery for one event and lead time.
pub(crate) async fn mark_manager_reminder_sent(
    pool: &PgPool,
    event_id: &EventId,
    lead_days: i32,
) -> Result<()> {
    sqlx::query!(
        r#"INSERT INTO event_manager_reminder_sends (event_id, lead_days)
        VALUES ($1, $2)
        ON CONFLICT (event_id, lead_days) DO NOTHING"#,
        event_id.get_ref(),
        lead_days
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// Return the id's of all events in status 'Running'
/// where all event dates are in the past.
pub(crate) async fn get_all_finished_event_ids(pool: &PgPool) -> Result<Vec<EventId>> {
    let mut conn = pool.acquire().await?;

    let event_ids: Vec<EventId> = query!(
        r#"SELECT
    e.id
FROM
    events e
WHERE
    e.lifecycle_status = 'Running'
    AND e.custom_date IS NULL
    AND (
    SELECT
        MAX(ed.date)
    FROM
        event_dates ed
    WHERE
        ed.event_id = e.id) < NOW()"#
    )
    .map(|row| row.id.into())
    .fetch_all(&mut *conn)
    .await?;

    Ok(event_ids)
}

fn map_event(row: &PgRow) -> Result<Event> {
    Ok(Event::new(
        row.try_get("id")?,
        row.try_get("created")?,
        row.try_get("closed")?,
        row.try_get("event_type")?,
        row.try_get("lifecycle_status")?,
        row.try_get("name")?,
        row.try_get("sort_index")?,
        row.try_get("short_description")?,
        row.try_get("description")?,
        row.try_get("image")?,
        row.try_get("light")?,
        Vec::new(),
        row.try_get("custom_date")?,
        row.try_get("duration_in_minutes")?,
        row.try_get("max_subscribers")?,
        row.try_get("max_waiting_list")?,
        row.try_get("price_member")?,
        row.try_get("price_non_member")?,
        row.try_get("cost_per_date")?,
        row.try_get("location")?,
        row.try_get("booking_template")?,
        row.try_get("payment_account")?,
        row.try_get("alt_booking_button_text")?,
        row.try_get("alt_email_address")?,
        row.try_get("external_operator")?,
        row.try_get("reminder_enabled")?,
        Vec::new(),
        row.try_get("payment_method")?,
    ))
}

#[cfg(test)]
mod db_integration_tests {
    use anyhow::Result;
    use chrono::{DateTime, Utc};

    use crate::models::{
        EventCustomField, EventCustomFieldType, EventType, LifecycleStatus, PartialEvent,
        PaymentMethod,
    };

    use super::*;

    #[sqlx::test]
    async fn test_event_manager_recipients_persist_privately_and_delete(
        pool: PgPool,
    ) -> Result<()> {
        let manager_recipients = vec![
            "manager@example.com".to_string(),
            "assistant@example.com".to_string(),
        ];
        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Draft),
            name: Some("Manager Recipients Event".to_string()),
            sort_index: Some(1),
            short_description: Some("Short desc".to_string()),
            description: Some("Full description".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(120),
            max_subscribers: Some(50),
            max_waiting_list: Some(10),
            price_member: Some("25.00".parse().unwrap()),
            price_non_member: Some("30.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            alt_email_address: Some("alt@example.com".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            manager_recipients: Some(manager_recipients.clone()),
            ..Default::default()
        };

        let (created, _) = write_event(&pool, partial).await?;
        assert_eq!(created.manager_recipients, Some(manager_recipients.clone()));
        assert_eq!(
            created.alt_email_address.as_deref(),
            Some("alt@example.com")
        );

        let public_events = get_events(
            &pool,
            false,
            Some(vec![LifecycleStatus::Draft]),
            false,
            false,
        )
        .await?;
        let public_json = serde_json::to_value(&public_events)?;
        assert!(public_json[0].get("manager_recipients").is_none());
        assert!(!public_json.to_string().contains("manager@example.com"));

        let admin_events = get_events(
            &pool,
            false,
            Some(vec![LifecycleStatus::Draft]),
            false,
            true,
        )
        .await?;
        let admin_json = serde_json::to_value(&admin_events)?;
        assert_eq!(
            admin_json[0]["manager_recipients"],
            serde_json::json!(manager_recipients)
        );

        let replacement_recipients = vec!["new-manager@example.com".to_string()];
        let (updated, _) = write_event(
            &pool,
            PartialEvent {
                id: Some(created.id),
                manager_recipients: Some(replacement_recipients.clone()),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(updated.manager_recipients, Some(replacement_recipients));

        let (cleared, _) = write_event(
            &pool,
            PartialEvent {
                id: Some(created.id),
                manager_recipients: Some(Vec::new()),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(cleared.manager_recipients, Some(Vec::new()));

        let (before_delete, _) = write_event(
            &pool,
            PartialEvent {
                id: Some(created.id),
                manager_recipients: Some(manager_recipients),
                ..Default::default()
            },
        )
        .await?;
        let event_id = before_delete.id;
        delete_event(&pool, event_id).await?;
        let recipient_count: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) AS \"count!\" FROM event_manager_recipients WHERE event_id = $1",
            event_id.get_ref()
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(recipient_count, 0);

        Ok(())
    }

    #[sqlx::test]
    async fn test_write_and_get_event(pool: PgPool) -> Result<()> {
        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Draft),
            name: Some("Test Event".to_string()),
            sort_index: Some(1),
            short_description: Some("Short desc".to_string()),
            description: Some("Full description".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(120),
            max_subscribers: Some(50),
            max_waiting_list: Some(10),
            price_member: Some("25.00".parse().unwrap()),
            price_non_member: Some("30.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            ..Default::default()
        };

        let (event, _) = write_event(&pool, partial).await?;
        assert_eq!(event.name, "Test Event");
        assert_eq!(event.event_type, EventType::Events);
        assert_eq!(event.lifecycle_status, LifecycleStatus::Draft);

        let fetched: Option<Event> = get_event(&pool, &event.id, false).await?;
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.id, event.id);
        assert_eq!(fetched.name, "Test Event");

        let partial = PartialEvent {
            id: Some(event.id),
            lifecycle_status: Some(LifecycleStatus::Published),
            name: Some("Updated Event".to_string()),
            ..Default::default()
        };

        let (updated, _) = write_event(&pool, partial).await?;
        assert_eq!(updated.name, "Updated Event");
        assert_eq!(updated.lifecycle_status, LifecycleStatus::Published);

        Ok(())
    }

    #[sqlx::test]
    async fn test_create_event_with_sepa_payment_method(pool: PgPool) -> Result<()> {
        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Draft),
            name: Some("SEPA Event".to_string()),
            sort_index: Some(1),
            short_description: Some("Short desc".to_string()),
            description: Some("Full description".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(120),
            max_subscribers: Some(50),
            max_waiting_list: Some(10),
            price_member: Some("25.00".parse().unwrap()),
            price_non_member: Some("30.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            payment_method: Some(PaymentMethod::SepaDirectDebit),
            ..Default::default()
        };

        let (event, _) = write_event(&pool, partial).await?;
        assert_eq!(event.name, "SEPA Event");
        assert_eq!(event.payment_method, PaymentMethod::SepaDirectDebit);

        let fetched: Option<Event> = get_event(&pool, &event.id, false).await?;
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.payment_method, PaymentMethod::SepaDirectDebit);

        Ok(())
    }

    #[sqlx::test]
    async fn test_payment_method_immutability(pool: PgPool) -> Result<()> {
        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Published),
            name: Some("Immutable Payment Method".to_string()),
            sort_index: Some(1),
            short_description: Some("Short desc".to_string()),
            description: Some("Full description".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(120),
            max_subscribers: Some(50),
            max_waiting_list: Some(10),
            price_member: Some("25.00".parse().unwrap()),
            price_non_member: Some("30.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            payment_method: Some(PaymentMethod::BankTransfer),
            ..Default::default()
        };

        let (event, _) = write_event(&pool, partial).await?;
        let event_id = event.id;
        assert_eq!(event.payment_method, PaymentMethod::BankTransfer);

        // Insert a subscriber and booking to block payment_method changes
        query!(
            r#"INSERT INTO event_subscribers (first_name, last_name, street, city, email, phone, member)
            VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            "Eve",
            "Green",
            "Main St",
            "Vienna",
            "eve@example.com",
            None::<String>,
            true
        )
        .execute(&pool)
        .await?;

        let subscriber_row =
            query!(r#"SELECT id FROM event_subscribers WHERE email = 'eve@example.com'"#,)
                .fetch_one(&pool)
                .await?;
        let subscriber_id = subscriber_row.id;

        query!(
            r#"INSERT INTO event_bookings (event_id, subscriber_id, enrolled, pre_booking, canceled, payment_id, payment_confirmed_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            event_id.get_ref(),
            subscriber_id,
            true,
            false,
            None::<DateTime<Utc>>,
            "pay_001",
            None::<DateTime<Utc>>,
        )
        .execute(&pool)
        .await?;

        // Attempt to change payment_method should fail
        let update_partial = PartialEvent {
            id: Some(event_id),
            payment_method: Some(PaymentMethod::SepaDirectDebit),
            ..Default::default()
        };

        let result = write_event(&pool, update_partial).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Cannot change payment_method after bookings exist"));

        Ok(())
    }

    #[sqlx::test]
    async fn test_write_event_rejects_multiple_price_relevant_fields(pool: PgPool) -> Result<()> {
        let cf1 = query!(
            r#"INSERT INTO event_custom_fields (name, type, price_relevant)
               VALUES ('Anzahl', 'Number', true)
               RETURNING id"#
        )
        .fetch_one(&pool)
        .await?;

        let cf2 = query!(
            r#"INSERT INTO event_custom_fields (name, type, price_relevant)
               VALUES ('Personen', 'Number', true)
               RETURNING id"#
        )
        .fetch_one(&pool)
        .await?;

        let custom_fields = vec![
            EventCustomField::new(
                cf1.id,
                "Anzahl".to_string(),
                EventCustomFieldType::Number,
                None,
                None,
                true,
            ),
            EventCustomField::new(
                cf2.id,
                "Personen".to_string(),
                EventCustomFieldType::Number,
                None,
                None,
                true,
            ),
        ];

        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Draft),
            name: Some("Two price-relevant fields".to_string()),
            sort_index: Some(0),
            short_description: Some("Short".to_string()),
            description: Some("Full".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(60),
            max_subscribers: Some(10),
            max_waiting_list: Some(5),
            price_member: Some("10.00".parse().unwrap()),
            price_non_member: Some("15.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            custom_fields: Some(custom_fields),
            ..Default::default()
        };

        let result = write_event(&pool, partial).await;
        assert!(
            result.is_err(),
            "write_event should reject more than one price-relevant custom field"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("At most one price-relevant custom field is allowed per event"),
            "unexpected error: {err}"
        );

        Ok(())
    }

    #[sqlx::test]
    async fn test_event_reads_return_custom_fields_in_slot_order(pool: PgPool) -> Result<()> {
        // Insert the fields so their id order is the reverse of the slot order
        // they get assigned to. Without an explicit ORDER BY the read queries
        // return whatever order the heap scan yields (insertion order here),
        // which silently breaks the positional custom_values contract used by
        // bookings and baked into the website at build time.
        let text_field = query!(
            r#"INSERT INTO event_custom_fields (name, type, price_relevant)
               VALUES ('Mannschaftsnamen', 'Text', false)
               RETURNING id"#
        )
        .fetch_one(&pool)
        .await?;

        let number_field = query!(
            r#"INSERT INTO event_custom_fields (name, type, price_relevant)
               VALUES ('Anzahl Mannschaften', 'Number', true)
               RETURNING id"#
        )
        .fetch_one(&pool)
        .await?;

        // Slots: custom_field_1 = number field, custom_field_2 = text field.
        let partial = PartialEvent {
            event_type: Some(EventType::Events),
            lifecycle_status: Some(LifecycleStatus::Draft),
            name: Some("Slot Order Event".to_string()),
            sort_index: Some(0),
            short_description: Some("Short".to_string()),
            description: Some("Full".to_string()),
            image: Some("test.png".to_string()),
            light: Some(false),
            duration_in_minutes: Some(60),
            max_subscribers: Some(10),
            max_waiting_list: Some(5),
            price_member: Some("10.00".parse().unwrap()),
            price_non_member: Some("15.00".parse().unwrap()),
            location: Some("Gym".to_string()),
            booking_template: Some("Template".to_string()),
            payment_account: Some("Account".to_string()),
            external_operator: Some(false),
            dates: Some(vec![Utc::now()]),
            custom_fields: Some(vec![
                EventCustomField::new(
                    number_field.id,
                    "Anzahl Mannschaften".to_string(),
                    EventCustomFieldType::Number,
                    Some(1),
                    Some(3),
                    true,
                ),
                EventCustomField::new(
                    text_field.id,
                    "Mannschaftsnamen".to_string(),
                    EventCustomFieldType::Text,
                    None,
                    None,
                    false,
                ),
            ]),
            ..Default::default()
        };

        let (written, _) = write_event(&pool, partial).await?;

        // get_event is the read path used by bookings.
        let fetched = get_event(&pool, &written.id, false)
            .await?
            .expect("event should exist");
        let names: Vec<&str> = fetched
            .custom_fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["Anzahl Mannschaften", "Mannschaftsnamen"],
            "get_event must return custom fields in slot order"
        );

        // The event returned by write_event reads the fields back through
        // the single-event query.
        let written_names: Vec<&str> = written
            .custom_fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(
            written_names,
            vec!["Anzahl Mannschaften", "Mannschaftsnamen"],
            "write_event must return custom fields in slot order"
        );

        Ok(())
    }
}
