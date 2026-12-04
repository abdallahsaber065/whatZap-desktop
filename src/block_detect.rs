//! Multi-signal detection of whether a 1:1 WhatsApp contact has blocked us.
//!
//! WhatsApp does not expose an explicit "blocked by contact" flag in the
//! protocol. To separate an actual block from someone who simply removed their
//! profile picture (`404 NotFound`) or lost internet connectivity (messages
//! stuck at 1 tick while profile picture/status are still accessible or no
//! other activity happens), this module evaluates independent signals together
//! and clears immediately on any positive proof of non-blocking.

use std::borrow::Cow;

use crate::i18n::{Locale, gettext};
use crate::model::ChatId;

/// Minimum age (seconds) an outgoing direct message must stay at `Sent`
/// (1 tick) before it counts as stuck rather than normal delivery latency.
pub const MIN_STUCK_AGE_SECS: i64 = 120;

/// Sustained stuck duration (seconds) that elevates a previously visible photo
/// turning 401 + bio 401 to `Confirmed`.
pub const CONFIRMED_VANISHED_STUCK_SECS: i64 = 15 * 60;

/// Sustained stuck duration (seconds) with 2+ messages + picture 401 + bio 401
/// that elevates to `Confirmed`.
pub const CONFIRMED_SUSTAINED_STUCK_SECS: i64 = 60 * 60;

/// How strongly the combined protocol and delivery signals point to a block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockLikelihood {
    #[default]
    None,
    /// Protocol privacy signals (401 on photo + about, or photo vanished to 401)
    /// without stuck direct messages yet. Could also be strict privacy settings.
    Possible,
    /// Protocol denial (401) combined with direct message(s) stuck at 1 tick,
    /// or cross-group activity after a stuck direct message.
    Likely,
    /// High-confidence convergence: stuck direct message + active in a shared
    /// group afterwards (proving active internet), OR full 401 convergence with
    /// sustained stuck messages.
    Confirmed,
}

impl BlockLikelihood {
    pub fn is_detected(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Result of probing the contact's profile picture via WhatsApp IQ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PictureAccess {
    #[default]
    Unknown,
    /// Profile picture is visible (`Found` or `picture_id` present).
    Visible,
    /// Contact genuinely has no profile picture set (`404 NotFound` / `204`).
    NotFound,
    /// Access denied (`401 not-authorized` / `403 forbidden`).
    NotAuthorized,
}

/// Result of probing the contact's About/Bio via WhatsApp `usync`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusAccess {
    #[default]
    Unknown,
    /// About/Bio lookup succeeded without authorization error.
    Visible,
    /// Access denied (`401 not-authorized` / `403 forbidden`).
    NotAuthorized,
}

/// Individual pieces of evidence contributing to a [`BlockCheckReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    PictureNotAuthorized,
    PictureVanishedToUnauthorized,
    StatusNotAuthorized,
    NoPresence,
    StuckMessages { count: u32, oldest_age_secs: i64 },
    GroupActiveAfterStuckSent,
}

/// Delivery and shared-group signals read from the local SQLite archive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArchiveBlockSignals {
    /// Outgoing direct messages (`from_me = 1, status = Sent`) sent after the
    /// latest delivered/read outgoing message and after the latest incoming
    /// message from this contact, and at least [`MIN_STUCK_AGE_SECS`] old.
    pub stuck_sent_count: u32,
    /// Timestamp (Unix seconds) of the oldest qualifying stuck `Sent` message.
    pub oldest_stuck_sent_ts: Option<i64>,
    /// True if the contact posted a message in any shared group more than 30s
    /// after `oldest_stuck_sent_ts` (proving their phone has active internet
    /// while our direct message stayed stuck at 1 tick).
    pub group_active_after_stuck_sent: bool,
    /// Timestamp of the latest positive delivery/reply in the direct chat.
    pub last_delivery_or_reply_ts: Option<i64>,
}

/// All protocol and archive signals fed into [`evaluate`].
#[derive(Clone, Debug, Default)]
pub struct BlockSignals {
    pub chat: ChatId,
    pub picture: PictureAccess,
    pub had_picture_before: bool,
    pub status: StatusAccess,
    pub has_presence: bool,
    pub archive: ArchiveBlockSignals,
    pub we_blocked_them: bool,
}

/// Evaluated result cached per contact and displayed in the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockCheckReport {
    pub chat: ChatId,
    pub checked_at: i64,
    pub likelihood: BlockLikelihood,
    pub picture: PictureAccess,
    pub had_picture_before: bool,
    pub status: StatusAccess,
    pub has_presence: bool,
    pub stuck_sent_count: u32,
    pub oldest_stuck_sent_ts: Option<i64>,
    pub group_active_after_stuck_sent: bool,
    pub reasons: Vec<BlockReason>,
}

impl BlockCheckReport {
    /// Observational header shown inside the Contact Info signals card.
    pub fn tag_label(&self, locale: Locale) -> Option<Cow<'static, str>> {
        match self.likelihood {
            BlockLikelihood::None => None,
            BlockLikelihood::Possible => Some(gettext(locale, "Some signals observed (not proof)")),
            BlockLikelihood::Likely => {
                Some(gettext(locale, "Multiple signals observed (not proof)"))
            }
            BlockLikelihood::Confirmed => {
                Some(gettext(locale, "Strong signals observed (not proof)"))
            }
        }
    }

    /// Disclaimer sentence shown in the Contact Info panel explaining privacy alternatives.
    pub fn disclaimer(&self, locale: Locale) -> Option<Cow<'static, str>> {
        match self.likelihood {
            BlockLikelihood::None => None,
            BlockLikelihood::Possible => Some(gettext(
                locale,
                "WhatsApp does not confirm blocks. Hidden photo or About can simply be privacy settings (for example, \"My contacts\" or \"Nobody\").",
            )),
            BlockLikelihood::Likely => Some(gettext(
                locale,
                "WhatsApp does not confirm blocks. These signals can point to a block, or simply strict privacy settings combined with an offline phone or changed number.",
            )),
            BlockLikelihood::Confirmed => Some(gettext(
                locale,
                "WhatsApp does not confirm blocks. Even with multiple signals combined, privacy settings, an offline device, or a number change can look similar.",
            )),
        }
    }

    /// Human-readable bullet lines listing every detected piece of evidence.
    pub fn reason_lines(&self, locale: Locale) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.reasons.len());
        for reason in &self.reasons {
            let line = match *reason {
                BlockReason::PictureVanishedToUnauthorized => gettext(
                    locale,
                    "Profile photo disappeared and now returns unauthorized (401)",
                )
                .into_owned(),
                BlockReason::PictureNotAuthorized => {
                    gettext(locale, "Profile photo access denied (401)").into_owned()
                }
                BlockReason::StatusNotAuthorized => {
                    gettext(locale, "About/bio access denied (401)").into_owned()
                }
                BlockReason::NoPresence => {
                    gettext(locale, "Online status and last seen unavailable").into_owned()
                }
                BlockReason::StuckMessages {
                    count,
                    oldest_age_secs,
                } => {
                    let duration = format_age(locale, oldest_age_secs);
                    if count == 1 {
                        gettext(
                            locale,
                            "1 message stuck at 1 tick (not delivered for {duration})",
                        )
                        .replace("{duration}", &duration)
                    } else {
                        gettext(
                            locale,
                            "{count} messages stuck at 1 tick (not delivered for {duration})",
                        )
                        .replace("{count}", &count.to_string())
                        .replace("{duration}", &duration)
                    }
                }
                BlockReason::GroupActiveAfterStuckSent => gettext(
                    locale,
                    "Contact sent messages in a shared group afterwards (has active internet)",
                )
                .into_owned(),
            };
            lines.push(line);
        }
        lines
    }

    /// Multi-line tooltip text combining the disclaimer and exact signals.
    pub fn tooltip(&self, locale: Locale) -> String {
        let mut out = String::new();
        if let Some(disclaimer) = self.disclaimer(locale) {
            out.push_str(&disclaimer);
        }
        let lines = self.reason_lines(locale);
        if !lines.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            for (index, line) in lines.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                }
                out.push_str("• ");
                out.push_str(line);
            }
        }
        out
    }

    /// Short toast summary after the user clicks "Check privacy & delivery signals".
    pub fn manual_toast(&self, locale: Locale, name: &str) -> String {
        match self.likelihood {
            BlockLikelihood::Confirmed => {
                gettext(locale, "Strong signals observed for {name} (not proof)")
                    .replace("{name}", name)
            }
            BlockLikelihood::Likely => {
                gettext(locale, "Multiple signals observed for {name} (not proof)")
                    .replace("{name}", name)
            }
            BlockLikelihood::Possible => gettext(
                locale,
                "Some signals observed for {name} (could be privacy settings)",
            )
            .replace("{name}", name),
            BlockLikelihood::None => {
                if self.picture == PictureAccess::NotFound && self.stuck_sent_count == 0 {
                    gettext(
                        locale,
                        "No block signals for {name} (contact has no profile photo)",
                    )
                    .replace("{name}", name)
                } else if self.stuck_sent_count > 0
                    && self.picture != PictureAccess::NotAuthorized
                    && self.status != StatusAccess::NotAuthorized
                    && !self.group_active_after_stuck_sent
                {
                    gettext(
                        locale,
                        "No block signals for {name} (contact may be offline)",
                    )
                    .replace("{name}", name)
                } else {
                    gettext(locale, "No block signals observed for {name}").replace("{name}", name)
                }
            }
        }
    }
}

fn format_age(locale: Locale, secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 86_400 {
        let days = secs / 86_400;
        if days == 1 {
            gettext(locale, "1 day").into_owned()
        } else {
            gettext(locale, "{n} days").replace("{n}", &days.to_string())
        }
    } else if secs >= 3_600 {
        let hours = secs / 3_600;
        if hours == 1 {
            gettext(locale, "1 hour").into_owned()
        } else {
            gettext(locale, "{n} hours").replace("{n}", &hours.to_string())
        }
    } else {
        let mins = (secs / 60).max(1);
        if mins == 1 {
            gettext(locale, "1 minute").into_owned()
        } else {
            gettext(locale, "{n} minutes").replace("{n}", &mins.to_string())
        }
    }
}

/// Evaluates all collected signals and returns a classified [`BlockCheckReport`].
pub fn evaluate(signals: &BlockSignals, now: i64) -> BlockCheckReport {
    let stuck_age = signals
        .archive
        .oldest_stuck_sent_ts
        .map(|ts| (now - ts).max(0))
        .unwrap_or(0);
    let has_stuck = signals.archive.stuck_sent_count > 0 && stuck_age >= MIN_STUCK_AGE_SECS;

    let mut report = BlockCheckReport {
        chat: signals.chat.clone(),
        checked_at: now,
        likelihood: BlockLikelihood::None,
        picture: signals.picture,
        had_picture_before: signals.had_picture_before,
        status: signals.status,
        has_presence: signals.has_presence,
        stuck_sent_count: if has_stuck {
            signals.archive.stuck_sent_count
        } else {
            0
        },
        oldest_stuck_sent_ts: if has_stuck {
            signals.archive.oldest_stuck_sent_ts
        } else {
            None
        },
        group_active_after_stuck_sent: has_stuck && signals.archive.group_active_after_stuck_sent,
        reasons: Vec::new(),
    };

    // Positive non-blocked proofs clear immediately.
    if signals.we_blocked_them || signals.has_presence || signals.picture == PictureAccess::Visible
    {
        return report;
    }

    let pic_denied = signals.picture == PictureAccess::NotAuthorized;
    let status_denied = signals.status == StatusAccess::NotAuthorized;
    let group_proof = has_stuck && signals.archive.group_active_after_stuck_sent;

    let likelihood = if group_proof
        && (pic_denied || status_denied || signals.picture == PictureAccess::NotFound)
    {
        // Direct message stuck at 1 tick + contact posted in a shared group
        // afterwards (proving active internet) + photo/bio unavailable.
        BlockLikelihood::Confirmed
    } else if pic_denied
        && status_denied
        && has_stuck
        && signals.archive.stuck_sent_count >= 2
        && stuck_age >= CONFIRMED_SUSTAINED_STUCK_SECS
    {
        // Full 401 denial on both photo and bio + 2+ messages undelivered > 1h.
        BlockLikelihood::Confirmed
    } else if pic_denied
        && signals.had_picture_before
        && status_denied
        && has_stuck
        && stuck_age >= CONFIRMED_VANISHED_STUCK_SECS
    {
        // Cached photo vanished into 401 + bio 401 + message undelivered >= 15m.
        BlockLikelihood::Confirmed
    } else if ((pic_denied || status_denied) && has_stuck) || group_proof {
        BlockLikelihood::Likely
    } else if (pic_denied && status_denied) || (pic_denied && signals.had_picture_before) {
        BlockLikelihood::Possible
    } else {
        BlockLikelihood::None
    };

    report.likelihood = likelihood;
    if likelihood.is_detected() {
        if pic_denied {
            if signals.had_picture_before {
                report
                    .reasons
                    .push(BlockReason::PictureVanishedToUnauthorized);
            } else {
                report.reasons.push(BlockReason::PictureNotAuthorized);
            }
        }
        if status_denied {
            report.reasons.push(BlockReason::StatusNotAuthorized);
        }
        report.reasons.push(BlockReason::NoPresence);
        if has_stuck {
            report.reasons.push(BlockReason::StuckMessages {
                count: signals.archive.stuck_sent_count,
                oldest_age_secs: stuck_age,
            });
        }
        if group_proof {
            report.reasons.push(BlockReason::GroupActiveAfterStuckSent);
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_750_000_000;

    fn base() -> BlockSignals {
        BlockSignals {
            chat: "5511999999999@s.whatsapp.net".into(),
            ..Default::default()
        }
    }

    #[test]
    fn removed_profile_photo_only_is_not_flagged() {
        let mut s = base();
        s.picture = PictureAccess::NotFound;
        s.had_picture_before = true;
        s.status = StatusAccess::Visible;
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::None);
        assert!(report.reasons.is_empty());
    }

    #[test]
    fn contact_without_internet_only_is_not_flagged() {
        let mut s = base();
        s.picture = PictureAccess::NotFound;
        s.status = StatusAccess::Visible;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 3,
            oldest_stuck_sent_ts: Some(NOW - 7200),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: Some(NOW - 10_000),
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::None);
    }

    #[test]
    fn visible_photo_always_clears_detection() {
        let mut s = base();
        s.picture = PictureAccess::Visible;
        s.status = StatusAccess::NotAuthorized;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 4,
            oldest_stuck_sent_ts: Some(NOW - 7200),
            group_active_after_stuck_sent: true,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::None);
    }

    #[test]
    fn visible_presence_always_clears_detection() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        s.has_presence = true;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 2,
            oldest_stuck_sent_ts: Some(NOW - 7200),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::None);
    }

    #[test]
    fn strict_privacy_without_stuck_messages_is_possible() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Possible);
        assert!(report.reasons.contains(&BlockReason::PictureNotAuthorized));
        assert!(report.reasons.contains(&BlockReason::StatusNotAuthorized));
    }

    #[test]
    fn unauthorized_photo_plus_stuck_message_is_likely() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::Visible;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 1,
            oldest_stuck_sent_ts: Some(NOW - 300),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Likely);
    }

    #[test]
    fn stuck_message_under_two_minutes_does_not_escalate() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 1,
            oldest_stuck_sent_ts: Some(NOW - 30),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Possible);
    }

    #[test]
    fn group_activity_after_stuck_dm_confirms_block() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::Unknown;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 1,
            oldest_stuck_sent_ts: Some(NOW - 600),
            group_active_after_stuck_sent: true,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Confirmed);
        assert!(
            report
                .reasons
                .contains(&BlockReason::GroupActiveAfterStuckSent)
        );
    }

    #[test]
    fn sustained_full_401_convergence_confirms_block() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 2,
            oldest_stuck_sent_ts: Some(NOW - 4000),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Confirmed);
    }

    #[test]
    fn vanished_photo_plus_bio_401_plus_15m_stuck_confirms_block() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.had_picture_before = true;
        s.status = StatusAccess::NotAuthorized;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 1,
            oldest_stuck_sent_ts: Some(NOW - 1000),
            group_active_after_stuck_sent: false,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::Confirmed);
        assert!(
            report
                .reasons
                .contains(&BlockReason::PictureVanishedToUnauthorized)
        );
    }

    #[test]
    fn contact_we_blocked_is_not_flagged_as_blocking_us() {
        let mut s = base();
        s.we_blocked_them = true;
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        s.archive = ArchiveBlockSignals {
            stuck_sent_count: 3,
            oldest_stuck_sent_ts: Some(NOW - 7200),
            group_active_after_stuck_sent: true,
            last_delivery_or_reply_ts: None,
        };
        let report = evaluate(&s, NOW);
        assert_eq!(report.likelihood, BlockLikelihood::None);
    }

    #[test]
    fn observational_labels_and_disclaimers_avoid_accusations() {
        let mut s = base();
        s.picture = PictureAccess::NotAuthorized;
        s.status = StatusAccess::NotAuthorized;
        s.archive.stuck_sent_count = 1;
        s.archive.oldest_stuck_sent_ts = Some(NOW - 300);
        let report = evaluate(&s, NOW);
        let label = report.tag_label(Locale::English).unwrap();
        assert!(label.contains("not proof"), "got {label}");
        assert!(!label.contains("Likely blocked"));
        let disclaimer = report.disclaimer(Locale::English).unwrap();
        assert!(disclaimer.contains("privacy"));
        let toast = report.manual_toast(Locale::English, "Alice");
        assert!(toast.contains("not proof"), "got {toast}");
    }
}
