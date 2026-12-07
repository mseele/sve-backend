use anyhow::Result;
use sqlx::PgPool;
use tracing::{error, info};

use super::{calendar, events};
use crate::calendar::CalendarApi;
use crate::email::{EmailGateway, RealEmailGateway};
use crate::models::{EventId, EventType};

pub(crate) async fn check_email_connectivity(email_gateway: &RealEmailGateway) {
    match email_gateway.test_connection().await {
        Ok(_) => info!("Email connectivity check passed"),
        Err(e) => error!(error = %e, "Email connectivity check failed"),
    }
}

pub(crate) async fn renew_calendar_watch(api: &dyn CalendarApi) {
    match calendar::renew_watch(api).await {
        Ok(_) => info!("Calendar watch renewed"),
        Err(e) => error!(error = %e, "Renewing the calendar watch failed"),
    }
}

/// send a reminder email for all events starting next week
pub(crate) async fn send_event_reminders(pool: &PgPool, email_gateway: &impl EmailGateway) {
    match events::notifications::send_event_reminders(pool, email_gateway).await {
        Ok(count) if count > 0 => info!(count, "Event reminders sent"),
        Ok(_) => (),
        Err(e) => error!(error = %e, "Sending event reminders failed"),
    }
}

/// Send operational reminders to event managers seven days before an event.
pub(crate) async fn send_manager_event_reminders(
    pool: &PgPool,
    email_gateway: &impl EmailGateway,
) -> Result<()> {
    match events::notifications::send_manager_event_reminders(pool, 7, email_gateway).await {
        Ok(count) if count > 0 => {
            info!(count, "Manager event reminders sent");
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => {
            error!(error = %e, "Sending manager event reminders failed");
            Err(e)
        }
    }
}

/// Complete all finished events.
pub(crate) async fn close_finished_events(pool: &PgPool, email_gateway: &impl EmailGateway) {
    match events::close_finished_running_events(pool, email_gateway).await {
        Ok(count) if count > 0 => info!(count, "Finished events closed"),
        Ok(_) => (),
        Err(e) => error!(error = %e, "Closing finished events failed"),
    }
}

/// send a reminder email for all bookings which are due with payment
pub(crate) async fn send_payment_reminders(
    pool: &PgPool,
    event_type: EventType,
    email_gateway: &impl EmailGateway,
) -> Result<()> {
    match events::notifications::send_payment_reminders(pool, event_type, email_gateway).await {
        Ok(count) if count > 0 => {
            info!(count, "Payment reminders sent");
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => {
            error!(error = %e, "Sending payment reminders failed");
            Err(e)
        }
    }
}

/// send participation confirmation after finished event
pub(crate) async fn send_participation_confirmation(
    pool: &PgPool,
    event_id: EventId,
    email_gateway: &impl EmailGateway,
) -> Result<()> {
    match events::notifications::send_participation_confirmation(pool, event_id, email_gateway)
        .await
    {
        Ok(count) if count > 0 => {
            info!(count, "Participation confirmations sent");
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => {
            error!(error = %e, "Sending participation confirmations failed");
            Err(e)
        }
    }
}
