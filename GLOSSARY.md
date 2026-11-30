# SVE Event Management

This context manages event configuration, bookings, and operational communication for SVE events.

## Language

**Manager recipient**:
An email address configured for an event to receive operational information about that event; it is not an event participant address by definition.
_Avoid_: Alternative email address (that is a separate event field)

**Calendar attachment**:
An ICS file attached to a booking-related email, carrying one VEVENT per event date, identified by the stable UID `sve-{event id}-{datetime}@sv-eutingen.de`. Booking confirmations publish it (`METHOD:PUBLISH`), cancellations retract it (`METHOD:CANCEL`), schedule-change mails publish the current dates and retract the removed ones.
_Avoid_: Invitation (invitations imply RSVP handling, which the backend deliberately does not provide)

**Event reminder**:
The automated email to an event's enrolled subscribers, with the task selecting events whose earliest date falls within the next six days. Per-event opt-out via `reminder_enabled` (on by default); sent at most once per event, tracked by `reminder_sent`.
_Avoid_: Manager reminder (the operational nudge to manager recipients), payment reminder (per unpaid booking)
