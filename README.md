# SVE Web Backend

SVE Website Backend written in Rust and deployed as Lambda on AWS

## Scheduled tasks

The external daily scheduler must invoke `GET /api/tasks/send_manager_event_reminders`
with the existing `x-api-key` task credential. This task sends manager reminders
seven calendar days before eligible events of either type start. Scheduler configuration is
maintained outside this repository.

## Logging

Logs are JSON on stdout and end up in CloudWatch. `RUST_LOG` selects the level
and defaults to `info` when it is unset or invalid.

`src/logging.rs` appends guard directives after `RUST_LOG`, so they hold even
when somebody sets `RUST_LOG=debug` in the Lambda console. Those guards keep
noisy and sensitive third-party targets quiet: `lettre` (raw SMTP dialogue,
`AUTH PLAIN` included), `sqlx` (statements and bind parameters), `reqwest`
(request headers) and the AWS SDK. Do not remove them; add a target there
instead of relying on console configuration.
