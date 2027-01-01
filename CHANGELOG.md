# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed
- A Kuwait number without 965 gets a clear message: add 965 in front.

## [0.5.0] - 2027-01-01

### Changed
- One API call takes up to 500 numbers, before 200. A longer list is split into groups of 500.
- The list of error codes matches the API documentation: ERR005 and ERR034 are gone.

### Fixed
- Bug fixes.
## [0.4.0] - 2026-12-30

### Added
- `UNKNOWN_OUTCOME` result code: a send that may have reached kwtSMS but got no clear answer is now reported as such and is never retried automatically. Check your account before you send it again.
- `send_with_ref()`: give a send your own reference so that a repeat of it is not sent twice (up to 200 numbers per call; more is refused and nothing is sent).
- `REFERENCE_REUSED` result code: a reference used again for a different message is refused and nothing is sent.
- In a bulk send, a batch that the API rejects with an HTTP error status now lists its ERR code instead of `NETWORK`.

### Changed
- Message cleaning keeps text such as "1 < 2", and phone numbers with digits other than 0-9, Arabic or Persian are refused.

### Fixed
- Bug fixes.

## [0.3.1] - 2026-12-24

### Changed
- The client writes a log file only when you give it a path. If you want a log, use a full path outside any web folder. A path that you already set in `KWTSMS_LOG_FILE` stays in use. Delete any `kwtsms.log` that an older version left in your project folder.

## [0.3.0] - 2026-12-09

### Added
- Error codes ERR034, ERR035, ERR036.

### Changed
- Credit values keep decimals: `points_charged` is `f64` in `SendResult` and `BulkSendResult`.
- Credit values use the exact decimal values when the API sends them.
- HTTP client dependency updated.

### Fixed
- Bug fixes.

## [0.2.0] - 2026-11-06

### Added
- Client identifies itself with its name and version; `KwtSms::with_app_name()` for your app.

### Changed
- Package author and license holder are now kwtSMS.
- `send_with_retry_wait()` added for an explicit retry wait.

## [0.1.10] - 2026-03-15

### Added

- Password masked in debug output.

### Changed

- Bug fixes.

## [0.1.9] - 2026-03-15

### Added

- Country-specific phone validation (82 countries).
- Trunk prefix handling.

### Changed

- Embedded CLI removed (replaced by standalone [kwtsms-cli](https://github.com/kwtsms/kwtsms-cli)).

## [0.1.8] - 2026-03-06

### Changed

- Maintenance.

## [0.1.7] - 2026-03-06

### Added

- Production OTP example.

## [0.1.6] - 2026-03-06

### Changed

- Maintenance.

## [0.1.5] - 2026-03-06

### Added

- Full README and CONTRIBUTING guides.

### Changed

- Maintenance.

## [0.1.4] - 2026-03-06

### Added

- README badges.

## [0.1.3] - 2026-03-06

### Fixed

- Bug fixes.

## [0.1.2] - 2026-03-06

### Fixed

- Bug fixes.

## [0.1.1] - 2026-03-06

### Changed

- Maintenance.

## [0.1.0] - 2026-03-06

### Added

- Initial release.
- Full API coverage: send, balance, validate, sender IDs, coverage, status, delivery reports.
- Phone number normalization and message cleaning.
- Bulk send with auto-batching and retry.
- Error codes mapped to action messages.
- `.env` support, JSONL logging and cached balance.
- Test suite.
