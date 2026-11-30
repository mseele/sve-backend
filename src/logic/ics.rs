use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Duration, Utc};
use icalendar::Event as IcsEvent;
use icalendar::{Calendar, Component, EventLike, EventStatus, Property};

use crate::models::{EmailAccount, EmailAttachment, Event, EventId};

const ORGANIZER_SV_EUTINGEN: &str = "SV Eutingen 1947 e.V.";

const ORGANIZER_FOERDERVEREIN: &str = "Förderverein des SV Eutingen 1947 e.V.";

const UID_DOMAIN: &str = "sv-eutingen.de";

/// Calendar attachment for a booking confirmation: one confirmed VEVENT per
/// event date, `METHOD:PUBLISH` (see ADR 0001). `None` when the event has no
/// machine-readable dates.
pub(crate) fn event_calendar(event: &Event, account: &EmailAccount) -> Option<EmailAttachment> {
    publish_calendar(event, account, &format!("{}.ics", event.name))
}

/// Published dates under an explicit file name, e.g. for schedule-change
/// mails where the mail distinguishes "entfallene" and "neue Termine".
pub(crate) fn publish_calendar(
    event: &Event,
    account: &EmailAccount,
    name: &str,
) -> Option<EmailAttachment> {
    if event.dates.is_empty() {
        return None;
    }
    let events = event
        .dates
        .iter()
        .map(|date| build_vevent(event, account, date, false))
        .collect();
    Some(attachment(name, build_calendar(events, "PUBLISH")))
}

/// Calendar attachment retracting the given dates: same UIDs as the publish
/// file, `METHOD:CANCEL` and `STATUS:CANCELLED`.
pub(crate) fn cancelled_calendar(
    event: &Event,
    account: &EmailAccount,
    dates: &[DateTime<Utc>],
) -> Option<EmailAttachment> {
    cancel_calendar(
        event,
        account,
        dates,
        &format!("stornierung-{}.ics", event.name),
    )
}

/// Retraction file under an explicit file name, e.g. for schedule-change
/// mails listing the removed dates.
pub(crate) fn cancel_calendar(
    event: &Event,
    account: &EmailAccount,
    dates: &[DateTime<Utc>],
    name: &str,
) -> Option<EmailAttachment> {
    if dates.is_empty() {
        return None;
    }
    let events = dates
        .iter()
        .map(|date| build_vevent(event, account, date, true))
        .collect();
    Some(attachment(name, build_calendar(events, "CANCEL")))
}

fn organizer_property(event: &Event, account: &EmailAccount) -> Property {
    let name = if event.external_operator {
        ORGANIZER_FOERDERVEREIN
    } else {
        ORGANIZER_SV_EUTINGEN
    };
    Property::new("ORGANIZER", format!("mailto:{}", account.address))
        .add_parameter("CN", name)
        .into()
}

fn date_uid(event_id: &EventId, date: &DateTime<Utc>) -> String {
    format!(
        "sve-{}-{}@{UID_DOMAIN}",
        event_id.get_ref(),
        date.format("%Y%m%dT%H%M%SZ")
    )
}

fn build_vevent(
    event: &Event,
    account: &EmailAccount,
    date: &DateTime<Utc>,
    cancelled: bool,
) -> IcsEvent {
    let mut vevent = IcsEvent::with_uid(&date_uid(&event.id, date))
        .summary(&event.name)
        .description(&event.short_description)
        .location(&event.location)
        .starts(*date)
        .ends(*date + Duration::minutes(i64::from(event.duration_in_minutes)))
        .append_property(organizer_property(event, account))
        .done();
    if cancelled {
        vevent.status(EventStatus::Cancelled);
    }
    vevent
}

fn build_calendar(events: Vec<IcsEvent>, method: &str) -> String {
    let mut calendar = Calendar::new();
    calendar.append_property(Property::new("METHOD", method));
    for event in events {
        calendar.push(event);
    }
    calendar.to_string()
}

fn attachment(name: &str, ics: String) -> EmailAttachment {
    EmailAttachment {
        name: name.to_string(),
        mime_type: "text/calendar".to_string(),
        data: STANDARD.encode(ics),
    }
}

#[cfg(test)]
mod tests {
    use bigdecimal::BigDecimal;
    use chrono::{TimeZone, Utc};
    use pretty_assertions::assert_eq;

    use crate::models::{EmailType, Event, EventType, LifecycleStatus, PaymentMethod};

    use super::*;

    fn sample_event(external_operator: bool, dates: Vec<DateTime<Utc>>) -> Event {
        Event::new(
            42,
            Utc::now(),
            None,
            EventType::Events,
            LifecycleStatus::Published,
            "Sommerfest".to_string(),
            0,
            "Ein Fest für alle".to_string(),
            "Beschreibung".to_string(),
            "img.png".to_string(),
            true,
            dates,
            None,
            120,
            10,
            5,
            BigDecimal::from(20),
            BigDecimal::from(25),
            None,
            "Sportplatz".to_string(),
            "Template".to_string(),
            Some("DE1234".to_string()),
            None,
            None,
            external_operator,
            true,
            Vec::new(),
            PaymentMethod::BankTransfer,
        )
    }

    fn decode(attachment: &EmailAttachment) -> String {
        String::from_utf8(STANDARD.decode(&attachment.data).unwrap()).unwrap()
    }

    /// Joins RFC 5545 folded lines (continuations start with a space) so
    /// assertions can check logical content instead of fold positions.
    fn unfold(ics: &str) -> String {
        ics.replace("\r\n ", "").replace("\n ", "")
    }

    #[test]
    fn test_event_calendar_publishes_single_date() {
        let event = sample_event(
            false,
            vec![Utc.with_ymd_and_hms(2026, 12, 5, 18, 0, 0).unwrap()],
        );
        let account = EmailAccount::new_for_test(EmailType::Info, "info@sv-eutingen.de");

        let attachment = event_calendar(&event, &account).unwrap();

        assert_eq!(attachment.name, "Sommerfest.ics");
        assert_eq!(attachment.mime_type, "text/calendar");
        let ics = decode(&attachment);
        assert!(ics.contains("METHOD:PUBLISH"), "no METHOD in: {ics}");
        assert!(
            ics.contains("UID:sve-42-20261205T180000Z@sv-eutingen.de"),
            "{ics}"
        );
        assert!(ics.contains("SUMMARY:Sommerfest"), "{ics}");
        assert!(ics.contains("LOCATION:Sportplatz"), "{ics}");
        assert!(ics.contains("DESCRIPTION:Ein Fest für alle"), "{ics}");
        assert!(ics.contains("DTSTART:20261205T180000Z"), "{ics}");
        assert!(ics.contains("DTEND:20261205T200000Z"), "{ics}");
        assert!(
            ics.contains("mailto:info@sv-eutingen.de"),
            "no organizer address in: {ics}"
        );
        assert!(
            ics.contains(&format!("CN={ORGANIZER_SV_EUTINGEN}")),
            "no organizer name in: {ics}"
        );
        assert!(!ics.contains("STATUS:CANCELLED"), "{ics}");
        assert!(ics.contains("BEGIN:VCALENDAR"), "{ics}");
    }

    #[test]
    fn test_event_calendar_skips_events_without_dates() {
        let event = sample_event(false, Vec::new());
        let account = EmailAccount::new_for_test(EmailType::Info, "info@sv-eutingen.de");

        assert!(event_calendar(&event, &account).is_none());
    }

    #[test]
    fn test_event_calendar_uses_foerderverein_when_external_operator() {
        let event = sample_event(
            true,
            vec![Utc.with_ymd_and_hms(2026, 12, 5, 18, 0, 0).unwrap()],
        );
        let account = EmailAccount::new_for_test(EmailType::Fitness, "fitness@sv-eutingen.de");

        let attachment = event_calendar(&event, &account).unwrap();
        let ics = unfold(&decode(&attachment));

        assert!(
            ics.contains(&format!("CN={ORGANIZER_FOERDERVEREIN}")),
            "no foerderverein name in: {ics}"
        );
        assert!(
            ics.contains("mailto:fitness@sv-eutingen.de"),
            "no organizer address in: {ics}"
        );
    }

    #[test]
    fn test_event_calendar_publishes_one_vevent_per_date() {
        let event = sample_event(
            false,
            vec![
                Utc.with_ymd_and_hms(2026, 12, 5, 18, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 12, 12, 18, 0, 0).unwrap(),
            ],
        );
        let account = EmailAccount::new_for_test(EmailType::Info, "info@sv-eutingen.de");

        let ics = decode(&event_calendar(&event, &account).unwrap());

        assert_eq!(ics.matches("BEGIN:VEVENT").count(), 2, "{ics}");
        assert!(
            ics.contains("UID:sve-42-20261205T180000Z@sv-eutingen.de"),
            "{ics}"
        );
        assert!(
            ics.contains("UID:sve-42-20261212T180000Z@sv-eutingen.de"),
            "{ics}"
        );
    }

    #[test]
    fn test_cancelled_calendar_retracts_given_dates() {
        let event = sample_event(
            true,
            vec![Utc.with_ymd_and_hms(2026, 12, 5, 18, 0, 0).unwrap()],
        );
        let account = EmailAccount::new_for_test(EmailType::Fitness, "fitness@sv-eutingen.de");
        let removed = vec![
            Utc.with_ymd_and_hms(2026, 12, 5, 18, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 6, 18, 0, 0).unwrap(),
        ];

        let attachment = cancelled_calendar(&event, &account, &removed).unwrap();

        assert_eq!(attachment.name, "stornierung-Sommerfest.ics");
        let ics = unfold(&decode(&attachment));
        assert!(ics.contains("METHOD:CANCEL"), "{ics}");
        assert!(ics.contains("STATUS:CANCELLED"), "{ics}");
        assert!(
            ics.contains("UID:sve-42-20261205T180000Z@sv-eutingen.de"),
            "{ics}"
        );
        assert!(
            ics.contains("UID:sve-42-20261206T180000Z@sv-eutingen.de"),
            "{ics}"
        );
        assert!(
            ics.contains(&format!("CN={ORGANIZER_FOERDERVEREIN}")),
            "no foerderverein name in: {ics}"
        );
        assert!(
            ics.contains("mailto:fitness@sv-eutingen.de"),
            "no organizer address in: {ics}"
        );
    }
}
