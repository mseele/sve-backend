# ADR 0001: ICS calendar attachments instead of RSVP invitations

## Status

Accepted (2026-11-28)

## Context

Booking-related emails (booking confirmation, waiting-list promotion,
cancellation, schedule change) should let participants carry their event
dates into their personal calendars. The email layer already supports
attachments (`EmailAttachment`), so the open question is the calendar-file
semantics: what kind of ICS we send, how entries are identified, and how
later mails update or retract them.

## Decision

1. **`METHOD:PUBLISH`, never `METHOD:REQUEST`.** The ICS is a plain
   attachment, not an invitation. There is no `ATTENDEE` and therefore no
   RSVP handling, no reply traffic to the event mailbox, and no duplicate
   detection heuristics in mail clients.
2. **One `VEVENT` per event date**, no `RRULE` recurrence. This mirrors how
   the rest of the backend treats `dates` as a plain list.
3. **Stable per-date UIDs** of the form
   `sve-{event id}-{datetime}@sv-eutingen.de`. A moved time therefore has
   a new UID; the schedule-change mail cancels the old datetime and
   publishes the new one, so no lingering entries remain.
4. **Cancellations send `METHOD:CANCEL`** with the same UIDs and
   `STATUS:CANCELLED`, so importing the file removes the entries.
   Schedule-change mails carry two files: current dates (`PUBLISH`) and
   removed dates (`CANCEL`), mirroring the mail body's "entfallene / neue
   Termine" structure.
5. **ORGANIZER carries the managing email account** as `mailto:` with the
   display name `SV Eutingen 1947 e.V.`, or
   `Förderverein des SV Eutingen 1947 e.V.` when the event's
   `external_operator` checkbox is set.
6. **Events without machine-readable dates** (`dates` empty, only a
   free-form `custom_date`) get no calendar attachment; the skip is silent.
7. **Waiting-list confirmations get no attachment.** Only mails to
   enrolled participants (booking confirmation, promotion confirmation)
   publish dates.

## Consequences

- Changing the UID scheme later would orphan every calendar entry already
  imported by participants; the scheme is effectively frozen once the
  first booking mail with an attachment is sent.
- Calendar entries are never silently *updated* in place; a changed time
  is a cancel-plus-publish pair, which clients handle reliably.
- RSVP-based workflows (head counts from calendar answers) stay out of
  reach unless this ADR is revisited.
