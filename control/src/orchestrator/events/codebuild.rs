use std::{borrow::Cow, collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use strum::{AsRefStr, Display as EnumDisplay, EnumString, IntoStaticStr};

pub(crate) mod extract {
    use serde::{
        de::{Deserializer, Error as DeserializeError, Unexpected},
        Deserialize,
    };
    use serde_json::Value;

    use super::{DateTime, Duration, Utc};

    /// Extract an integer value from the stringified `version` value CodeBuild sends
    /// as part of the `detail` object in event messages
    #[inline(always)]
    pub(crate) fn event_version<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<u64, D::Error> {
        let invalid_value = |number: &dyn std::fmt::Debug| {
            D::Error::invalid_value(
                Unexpected::Other(&format!("{number:?}")),
                &"integer-like numeric value",
            )
        };

        match Value::deserialize(deserializer)? {
            Value::Null => Ok(0),
            Value::Number(number) => number.as_u64().ok_or_else(|| invalid_value(&number)),
            Value::String(number) => number.parse::<u64>().map_err(D::Error::custom),
            version => Err(invalid_value(&version)),
        }
    }

    /// Extract an integer value from whatever inconsistent nonsense CodeBuild sends
    /// for the `detail.additional-information.build-number` field of an incoming event
    #[inline(always)]
    pub(crate) fn build_number<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        Value::deserialize(deserializer).and_then(|value| match value {
            Value::Null => Ok(None),
            Value::Number(number) => Ok(number.as_u64()),
            Value::String(number) => number
                .parse::<u64>()
                .map(Option::<u64>::Some)
                .map_err(D::Error::custom),
            value => Err(D::Error::invalid_type(
                Unexpected::Other(value.as_str().unwrap()),
                &"integer-like numeric value",
            )),
        })
    }

    /// Strip the ARN prefix from the value of the `detail.build-id` field of a CodeBuild event
    ///
    /// Note: this ensures the resulting values match the format expected/used by `control` database
    #[inline(always)]
    pub(crate) fn build_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        let value = String::deserialize(deserializer)?;
        let (_, build_id) = value.rsplit_once('/').unwrap_or(("", &value));
        Ok(build_id.to_string())
    }

    /// Extract a valid [`DateTime`](DateTime) from a CodeBuild-formatted timestamp string
    ///
    /// > Note: CodeBuild *appears* to consistently send these timestamps in a human-oriented
    /// > format of:
    /// > ```text
    /// > {month} {day}, {year} {hour}:{minute}:{second} {meridiem}
    /// > ```
    /// > wherein:
    /// > - `{month}`: abbreviated month name
    /// >   - examples: `Mar`, `Oct`, `Dec`
    /// > - `{day}`: unpadded integer day-of-month
    /// >   - examples: `1`, `5`, `15`, `28`
    /// > - `{year}`: four-digit year
    /// >   - examples: `1850`, `1970`, `2024`
    /// > - `{hour}`: unpadded, integer 12-hour-clock hour
    /// >   - examples: `1`, `8`, `10`, `12`
    /// > - `{minute}`: zero-padded integer minute-of-hour
    /// >   - examples: `00`, `05`, `15`, `55`
    /// > - `{second}`: zero-padded integer second-of-minute
    /// >   - examples: `00`, `08`, `24`, `58`
    /// > - `{meridiem}`: time-of-day indicator
    /// >   - examples: `AM`, `PM`
    /// >
    /// > In standard unix `strftime` notation, this format would be: `%b %e, %Y %I:%M:%S %p`
    /// >
    /// > Example values (from real events received in production)
    /// > - `Oct 10, 2024 7:41:35 PM`
    /// > - `Nov 8, 2024 9:10:11 AM`
    /// > - `Dec 14, 2024 4:04:27 PM`
    #[inline(always)]
    pub(crate) fn datetime<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let value = String::deserialize(deserializer)?;

        chrono::NaiveDateTime::parse_from_str(&value, "%b %e, %Y %I:%M:%S %p")
            .map(|value| value.and_utc())
            .map_err(|error| {
                tracing::warn!(
                    ?value,
                    "received CodeBuild timestamp with unexpected format"
                );

                D::Error::custom(error)
            })
    }

    /// Extract a valid [`Duration`](Duration) from a CodeBuild-supplied duration value
    ///
    /// > Note: CodeBuild appears to send a `duration-in-seconds` value every time it sends
    /// > `start` and `end` time values for a given *thing*. For example, if an event has both
    /// > `completed-phase-start` and `completed-phase-end` values it will also have a
    /// > `completed-phase-duration-seconds` value as well.
    ///
    /// > Additional Note: from observed behavior, neither gods nor men know what datatype
    /// > CodeBuild will send duration values as, only CodeBuild knows. Frustratingly, CodeBuild
    /// > appears to have sworn a blood-oath of bitter vengeance against even the *concept* of
    /// > internal consistency, and would sooner see engineers laid into this barren earth than
    /// > divulge any kind of useful information about its event message structure. We once asked
    /// > CodeBuild if it might one day entertain even the *idea* of engineering teams being able
    /// > to be relatively sure they  can reliably deserialize event messages at which point
    /// > CodeBuild flew into a frothing rage, and threatened to start sending future event messages
    /// > in a mixture of XML and (quote) "straight up omens, bro".
    #[inline(always)]
    pub(crate) fn duration_from_seconds<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        Value::deserialize(deserializer).and_then(|value| match value {
            Value::Null => Ok(Duration::ZERO),
            Value::Number(number) => Ok(number
                .as_f64()
                .map(Duration::from_secs_f64)
                .unwrap_or(Duration::ZERO)),
            value => Err(D::Error::invalid_type(
                Unexpected::Other(&format!("{value:?}")),
                &"integer-like numeric value",
            )),
        })
    }

    #[cfg(test)]
    mod tests {
        use chrono::{DateTime, TimeZone, Utc};
        use pretty_assertions::assert_eq;
        use rstest::rstest;
        use serde_assert::{Deserializer, Token};

        /// Test that the `datetime` extraction utility properly handles known-tricky edge cases
        /// in  datetime parsing (e.g. non-padded hours)
        #[rstest]
        #[case::padded_day("Mar 05, 2020 1:01:01 AM", Utc.with_ymd_and_hms(2020, 3, 5, 1, 1, 1).unwrap())]
        #[case::padded_hour("Aug 8, 2020 08:08:08 AM", Utc.with_ymd_and_hms(2020, 8, 8, 8, 8, 8).unwrap())]
        #[case::early_january("Jan 1, 2020 1:01:01 AM", Utc.with_ymd_and_hms(2020, 1, 1, 1, 1, 1).unwrap())]
        #[case::late_february("Feb 28, 2024 10:45:55 AM", Utc.with_ymd_and_hms(2024, 2, 28, 10, 45, 55).unwrap())]
        #[case::leap_year_feb("Feb 29, 2024 5:55:55 PM", Utc.with_ymd_and_hms(2024, 2, 29, 17, 55, 55).unwrap())]
        #[case::early_october("Oct 9, 2024 7:41:35 PM", Utc.with_ymd_and_hms(2024, 10, 9, 19, 41, 35).unwrap())]
        #[case::mid_october("Oct 24, 2024 7:41:35 PM", Utc.with_ymd_and_hms(2024, 10, 24, 19, 41, 35).unwrap())]
        #[case::late_december("Dec 31, 2024 7:41:35 PM", Utc.with_ymd_and_hms(2024, 12, 31, 19, 41, 35).unwrap())]
        fn test_datetime_extraction(
            #[case] value: String,
            #[case] expected: DateTime<Utc>,
        ) -> anyhow::Result<()> {
            let tokens: [Token; 1] = [Token::Str(value)];

            let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
            let result = super::datetime(&mut deserializer)?;

            assert_eq!(result, expected);

            Ok(())
        }
    }
}

#[cfg(any(test, feature = "integration-tests"))]
mod serialize {
    use super::{DateTime, Duration, Serialize, Utc};

    /// Serialize the provided `DateTime` back to CodeBuild's format
    #[inline(always)]
    pub(crate) fn datetime<S: serde::Serializer>(
        value: &DateTime<Utc>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        format!("{}", value.format("%b %e, %Y %I:%M:%S %p")).serialize(serializer)
    }

    /// Serialize the provided value as a string
    #[inline(always)]
    pub(crate) fn to_string<S: serde::Serializer, T: ToString>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.to_string().serialize(serializer)
    }

    /// Serialize the provided duration as integer seconds
    #[inline(always)]
    pub(crate) fn integer_seconds<S: serde::Serializer>(
        value: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.as_secs().serialize(serializer)
    }
}

/// A CodeBuild event notification
/// [ref](https://docs.aws.amazon.com/codebuild/latest/userguide/sample-build-notifications.html)

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Serialize)
)]
pub struct CodeBuildEvent {
    /// A unique identifier for the event
    ///
    /// Note: these appear to be UUIDv4 strings
    /// and while we can probably rely on them
    /// to be unique *by value*, we explicitly
    /// cannot rely on them to be unique within
    /// the context of an "event set"
    pub id: String,

    /// The [RFC 3339] formatted timestamp of *Something™*
    ///
    /// Note: Nowhere in the AWS docs does it specify
    /// what this timestamp it *actually* taken from,
    /// is related to, or originates from. It could be
    /// when the event being reported actually occurred,
    /// it could be when EventBridge actually received
    /// the event from CodeBuild, or it could be when
    /// EventBridge actually sent the message to whatever
    /// target the matching rule has configured.
    ///
    /// From ***observed behavior** though, it appears
    /// that the timestamp for any given event is temporally
    /// consistent within an "event set". That means that
    /// while we can't use it exclusively to determine
    /// event ordering *globally*, we *can* use it to
    /// assist in debugging ordering issues in general.
    ///
    /// [RFC 3339]: https://datatracker.ietf.org/doc/html/rfc3339
    pub time: DateTime<Utc>,

    /// The details of what specifically caused the event
    /// to be emitted, or what happened to / changed about
    /// the build the event refers to
    pub detail: CodeBuildEventDetail,

    /// Other key-value pairs that `control` doesn't
    /// currently care about, but may be helpful for
    /// debugging, or reporting / metrics purposes.
    ///
    /// Currently ignored fields include:
    /// - `region`
    /// - `source`
    /// - `account`
    /// - `version`
    /// - `resources`
    /// - `detail-type`
    #[serde(flatten)]
    pub ignored: HashMap<String, serde_json::Value>,
}

#[cfg(any(test, feature = "integration-tests"))]
impl Default for CodeBuildEvent {
    fn default() -> Self {
        Self {
            id: ulid::Ulid::new().to_string(),
            time: Utc::now(),
            ignored: Default::default(),
            detail: CodeBuildEventDetail::default(),
        }
    }
}

impl CodeBuildEvent {
    /// Get the value of the event's top-level `detail-type` field
    pub fn detail_type(&self) -> Cow<'_, str> {
        Cow::Borrowed(
            {
                match &self.detail {
                    CodeBuildEventDetail::BuildStateChange { .. }
                    | CodeBuildEventDetail::BuildPhaseChange { .. } => {
                        // for recognized event types, the `detail-type` key will
                        // have been flattened into the `ignored` field
                        self.ignored.get("detail-type")
                    }
                    CodeBuildEventDetail::Unknown { detail } => {
                        // serde will have flattened the entire event into the `detail` key
                        detail.get("detail-type")
                    }
                }
            }
            .and_then(|value| value.as_str())
            .unwrap_or("Unknown"),
        )
    }
}

/// The `additional-information` object from a CodeBuild event
///
/// > Note: full, absolute path(in JMESPath notation)
/// > would be `detail.additional-information`
#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Default, Serialize)
)]
#[serde(rename_all = "kebab-case")]
pub struct AdditionalEventInformation {
    /// The AWS-issued identifier of the user
    /// or role that started the build  the
    /// event pertains to
    pub initiator: String,

    /// The timestamp of when the build to
    /// which the event pertains was started
    ///
    /// > Note: see [`datetime`](extract::datetime)
    /// > extractor function for details about the
    /// > quirks of CodeBuild timestamp fields
    #[cfg_attr(
        any(test, feature = "integration-tests"),
        serde(serialize_with = "serialize::datetime",)
    )]
    #[serde(alias = "build-start-time", deserialize_with = "extract::datetime")]
    pub start_time: DateTime<Utc>,

    /// The sequential "attempt" identifier
    /// of the build the event pertains to
    ///
    /// > Note: the description above is
    /// > consistent with observed behavior.
    /// > The AWS docs somehow explain even
    /// > less about CodeBuild events than
    /// > then do about [ECS Events](super::ecs)
    #[serde(default, deserialize_with = "extract::build_number")]
    pub build_number: Option<u64>,

    /// Boolean indicator of whether the build
    /// the event pertains to has reached the
    /// `COMPLETED` phase
    ///
    /// > Note: This field may also be set to
    /// > `true` if the associated build has
    /// > failed entirely. We do not currently
    /// > have enough data to say one way or
    /// > the other base on observed behavior
    pub build_complete: bool,

    /// Passthrough of user-supplied source
    /// version value. Corresponds to the
    /// `--source-version` argument to the
    /// cli command `aws codebuild start-build`
    ///
    /// > Note: specifically as it pertains to
    /// > `control`, this value will (currently)
    /// > always be the version value of the S3
    /// > object corresponding to the source
    /// > archive of the user's project being
    /// > built [[ref]]
    ///
    /// [ref]: https://docs.aws.amazon.com/AmazonS3/latest/userguide/versioning-workflows.html
    pub source_version: String,

    /// An array containing additional details
    /// about all the phases completed by the
    /// build to which the event pertains
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<CodeBuildPhaseDetail>,

    /// The environment of the build, including
    /// architecture and build instance size. This
    /// struct also contains Environment Variables
    /// for the build.
    pub environment: CodeBuildEnvironment,
}

/// A single entry in the `phases` array of a CodeBuild event
///
/// > Note: full, absolute path (in JMESPath notation)
/// > would be `detail.additional-information.phases[*]`
#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Serialize)
)]
#[serde(rename_all = "kebab-case")]
pub struct CodeBuildPhaseDetail {
    /// Build phase name
    #[serde(alias = "phase-type")]
    pub phase: BuildPhase,

    /// The state the build phase ended in
    #[serde(default, alias = "phase-status")]
    pub status: BuildPhaseStatus,

    /// Additional information about a
    /// build phase that errored [[ref]]
    ///
    /// [ref]:https://docs.aws.amazon.com/codebuild/latest/APIReference/API_PhaseContext.html
    #[serde(default, alias = "phase-context")]
    pub context: serde_json::Value,

    /// The total amount of time spent
    /// in the associated build phase
    #[serde(
        default,
        alias = "duration-in-seconds",
        deserialize_with = "extract::duration_from_seconds"
    )]
    #[cfg_attr(
        any(test, feature = "integration-tests"),
        serde(serialize_with = "serialize::integer_seconds",)
    )]
    pub duration: Duration,

    /// The timestamp of when the build
    /// exited the indicated given phase
    #[cfg_attr(
        any(test, feature = "integration-tests"),
        serde(serialize_with = "serialize::datetime",)
    )]
    #[serde(default = "Utc::now", deserialize_with = "extract::datetime")]
    pub end_time: DateTime<Utc>,

    /// The timestamp of when the build
    /// entered the indicated given phase
    #[cfg_attr(
        any(test, feature = "integration-tests"),
        serde(serialize_with = "serialize::datetime",)
    )]
    #[serde(deserialize_with = "extract::datetime")]
    pub start_time: DateTime<Utc>,
}

/// A Codebuild build environment, including architecture,
/// docker image and environment variables.
#[derive(Clone, Default, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Serialize)
)]
#[serde(rename_all = "kebab-case")]
pub struct CodeBuildEnvironment {
    /// The build instance docker image
    pub image: String,

    /// Whether to run the build job in docker privileged
    /// mode. This is necessary for some operations
    pub privileged_mode: bool,

    /// The size of the builder instance
    pub compute_type: String,

    /// The architecture of the build
    #[serde(rename = "type")]
    pub arch: String,

    /// Environment variables associated with the build
    pub environment_variables: Vec<CodeBuildEnvironmentVariable>,
}

/// A single Codebuild build environment variable.
#[derive(Clone, Default, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Serialize)
)]
#[serde(rename_all = "kebab-case")]
pub struct CodeBuildEnvironmentVariable {
    /// The key key-pair of the environment variable
    pub name: String,

    /// The serialization format of the environment variable
    #[serde(rename = "type")]
    pub content_type: String,

    /// The value key-pair of the environment variable
    pub value: String,
}

#[cfg_attr(doc, aquamarine::aquamarine)]
/// The possible "phases" a CodeBuild run
/// can be in or transitioning towards
///
/// Note: the AWS docs do not explain or really
/// even mention what each of the possible build
/// phase values actually means or how/when a
/// build goes from one to another.
///
/// According to [this diagram](https://docs.aws.amazon.com/codebuild/latest/userguide/view-build-details-phases.html)
/// though, they should always be unidirectional
/// and follow this ordering:
///
/// ```mermaid
/// flowchart TD
///   SUBMITTED --> QUEUED
///   QUEUED --> PROVISIONING
///   PROVISIONING --> DOWNLOAD_SOURCE
///   PROVISIONING -- FAILED --> COMPLETED
///   DOWNLOAD_SOURCE --> INSTALL
///   DOWNLOAD_SOURCE -- FAILED --> UPLOAD_ARTIFACTS -- FROM FAILED --> COMPLETED
///   INSTALL --> PRE_BUILD
///   INSTALL -- FAILED --> UPLOAD_ARTIFACTS -- FROM FAILED --> COMPLETED
///   PRE_BUILD --> BUILD
///   PRE_BUILD -- FAILED --> UPLOAD_ARTIFACTS -- FROM FAILED --> COMPLETED
///   BUILD --> POST_BUILD
///   POST_BUILD --> UPLOAD_ARTIFACTS
///   UPLOAD_ARTIFACTS --> FINALIZING
///   FINALIZING --> COMPLETED
/// ```
/// > **Important:** per the AWS docs, the `UPLOAD_ARTIFACTS`
/// > phase is always attempted, even if the `BUILD` phase fails
///
/// It is worth noting that a few of the phases very
/// likely correspond to matching sections of the
/// [buildspec](https://docs.aws.amazon.com/codebuild/latest/userguide/build-spec-ref.html#build-spec.phases.build)
#[derive(
    Eq,
    Copy,
    Clone,
    Debug,
    PartialEq,
    AsRefStr,
    sqlx::Type,
    EnumString,
    EnumDisplay,
    Deserialize,
    IntoStaticStr,
)]
#[cfg_attr(any(test, feature = "integration-tests"), derive(Default, Serialize))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE", ascii_case_insensitive)]
pub enum BuildPhase {
    /// The build run is actively executing
    /// `buildspec.phases.build.commands`
    Build,

    /// The build has been enqueued, and will
    /// be started when capacity to do so is
    /// available in the build fleet
    Queued,

    /// The build run is actively executing
    /// `buildspec.phases.install.commands`
    Install,

    /// The build has finished
    Completed,

    /// The build run is actively executing
    /// `buildspec.phases.pre_build.commands`
    #[strum(
        serialize = "PreBuild",
        serialize = "pre_build",
        serialize = "pre-build",
        serialize = "pre build"
    )]
    PreBuild,

    /// The build has been acknowledged and
    /// accepted by CodeBuild / the builder
    #[cfg_attr(any(test, feature = "integration-tests"), default)]
    Submitted,

    /// The build run has finished uploading
    /// any generated artifacts, and is now
    /// handling teardown/clean up as needed
    Finalizing,

    /// The build run is actively executing
    /// `buildspec.phases.post_build.commands`
    #[strum(
        serialize = "PostBuild",
        serialize = "post_build",
        serialize = "post-build",
        serialize = "post build"
    )]
    PostBuild,

    /// The builder is preparing the various
    /// connections and attachments the build
    /// may require or has requested
    Provisioning,

    /// The builder is actively pulling down
    /// the source archive to be built
    #[strum(
        serialize = "DownloadSource",
        serialize = "download_source",
        serialize = "download-source",
        serialize = "download source"
    )]
    DownloadSource,

    /// The builder is uploading any artifacts
    /// produced by the build to their configured
    /// destinations (e.g. image(s) -> ECR)
    #[strum(
        serialize = "UploadArtifacts",
        serialize = "upload_artifacts",
        serialize = "upload-artifacts",
        serialize = "upload artifacts"
    )]
    UploadArtifacts,
}

/// The possible values for the end state
/// of a given "phase" in a CodeBuild run.
///
/// This enum covers both the variants from the Phase Status and Build Status fields.
/// When looking at one of the event types, not all variants below are possible, for example:
/// For build state, the only possible variants are Pending, Failed, and Succeeded.
///
/// Note: the AWS docs do not explain or really
/// even mention what each of the possible build
/// phase status values actually means or how/when
/// a given build phase enters one vs. another.
#[cfg_attr(any(test, feature = "integration-tests"), derive(strum::EnumIter))]
#[derive(Eq, Clone, Debug, Default, PartialEq, AsRefStr, EnumString, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "snake_case", ascii_case_insensitive)]
pub enum BuildPhaseStatus {
    /// The build phase faulted
    ///
    /// Note: we haven't seen this
    /// in the wild yet, and so do
    /// not yet know definitively
    /// what might cause it
    Fault,

    /// The build or build phase failed
    #[strum(
        serialize = "error",
        serialize = "failed",
        serialize = "errored",
        serialize = "failure",
        to_string = "failed"
    )]
    Failed,

    /// The build or build phase has been
    /// queued up and will be started soon
    Pending,

    /// The build or build phase was
    /// stopped either by explicit user
    /// request or due to circuit breaking
    Stopped,

    /// The build phase didn't / couldn't
    /// be completed within its configured
    /// timeframe, and so was timed out
    #[strum(
        serialize = "TimedOut",
        serialize = "timed out",
        serialize = "timed_out",
        serialize = "timed-out",
        to_string = "timed_out"
    )]
    TimedOut,

    /// The build or build phase finished
    /// without an error
    #[strum(
        serialize = "success",
        serialize = "succeeded",
        serialize = "successful",
        to_string = "succeeded"
    )]
    Succeeded,

    /// The build or build phase is still
    /// actively executing / running
    #[default]
    #[strum(
        serialize = "InProgress",
        serialize = "in progress",
        serialize = "in_progress",
        serialize = "in-progress",
        to_string = "in_progress"
    )]
    InProgress,

    /// The client did something wrong that
    /// caused it to be disconnected from
    /// the builder
    #[strum(
        serialize = "ClientError",
        serialize = "client error",
        serialize = "client_error",
        serialize = "client-error",
        to_string = "client_error"
    )]
    ClientError,

    /// Compatibility variant for logging
    /// and ease of debugging
    ///
    /// > Note: CodeBuild will never send
    /// > a status of `UNKNOWN` but for
    /// > internal ease of mapping the
    /// > variant captures the unknown
    /// > value
    #[strum(default)]
    #[serde(untagged)]
    Unknown(String),
}

/// The `detail` field of a CodeBuild [event](CodeBuildEvent)
#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(
    any(test, feature = "integration-tests"),
    derive(Eq, PartialEq, Serialize)
)]
#[serde(untagged)]
pub enum CodeBuildEventDetail {
    /// Notice that a build run has transitioned
    /// from a previous phase into a new one, and
    /// details of the now-completed phase
    #[serde(rename_all = "kebab-case")]
    BuildPhaseChange {
        /// Unknown, may serve a similar purpose
        /// to the `detail.version` field of ECS
        /// events, but currently appears to be
        /// a static value of `"1"`
        #[cfg_attr(
            any(test, feature = "integration-tests"),
            serde(serialize_with = "serialize::to_string")
        )]
        #[serde(deserialize_with = "extract::event_version")]
        version: u64,

        /// The associated build's unique
        /// CodeBuild-issued identifier
        #[serde(deserialize_with = "extract::build_id")]
        build_id: String,

        /// The name of the AWS CodeBuild
        /// project that was/is being built
        ///
        /// Note: in `control`'s case, this
        /// *should* always be the same as
        /// the internal id of the target user
        /// project, e.g. `proj_01J5AYYKX1WZX51F8GBTH269XB`
        project_name: String,

        /// The name of the build phase whose
        /// completion caused the event to be
        /// emitted by CodeBuild
        completed_phase: BuildPhase,

        /// The state in which the build
        /// phase ended
        completed_phase_status: BuildPhaseStatus,

        /// The timestamp of when the build
        /// run exited the referenced phase
        #[cfg_attr(
            any(test, feature = "integration-tests"),
            serde(serialize_with = "serialize::datetime",)
        )]
        #[serde(deserialize_with = "extract::datetime")]
        completed_phase_end: DateTime<Utc>,

        /// The timestamp of when the build
        /// run entered the referenced phase
        #[cfg_attr(
            any(test, feature = "integration-tests"),
            serde(serialize_with = "serialize::datetime",)
        )]
        #[serde(deserialize_with = "extract::datetime")]
        completed_phase_start: DateTime<Utc>,

        /// The absolute amount of time (in
        /// seconds) the build run spent in
        /// the referenced phase
        #[serde(
            alias = "completed-phase-duration-seconds",
            deserialize_with = "extract::duration_from_seconds"
        )]
        #[cfg_attr(
            any(test, feature = "integration-tests"),
            serde(serialize_with = "serialize::integer_seconds",)
        )]
        completed_phase_duration: Duration,

        /// Additional information about the
        /// event's associated build phase
        additional_information: AdditionalEventInformation,
    },

    /// Notice that (and how) the real-world state
    /// of a CodeBuild build run has changed
    #[serde(rename_all = "kebab-case")]
    BuildStateChange {
        /// Unknown, may serve a similar purpose
        /// to the `detail.version` field of ECS
        /// events, but currently appears to be
        /// a static value of `"1"`
        #[cfg_attr(
            any(test, feature = "integration-tests"),
            serde(serialize_with = "serialize::to_string")
        )]
        #[serde(deserialize_with = "extract::event_version")]
        version: u64,

        /// The associated build's unique
        /// CodeBuild-issued identifier
        #[serde(deserialize_with = "extract::build_id")]
        build_id: String,

        /// The current real-world status
        /// of the referenced build
        build_status: BuildPhaseStatus,

        /// The name of the AWS CodeBuild
        /// project that was/is being built
        ///
        /// Note: in `control`'s case, this
        /// *should* always be the same as
        /// the internal id of the target user
        /// project, e.g. `proj_01J5AYYKX1WZX51F8GBTH269XB`
        project_name: String,

        /// The name of the build phase the
        /// associated build is currently in
        current_phase: BuildPhase,

        /// Additional information about
        /// the event's associated build
        additional_information: AdditionalEventInformation,
    },

    /// Details of a currently ignored or unused
    /// event type. In theory, we shouldn't ever
    /// see this variant contructed while running
    /// in production due to the EventBridge [rule]
    /// filtering out any event that isn't either a
    /// build state or build phase change. The variant
    /// is defined for the sake of completeness, and
    /// to ease future development in the event it
    /// becomes necessary or advantageous to react
    /// to them, AWS introduces new event types,
    /// etc ...
    ///
    /// Currently unused/ignored event types:
    /// - `AWS API Call Via CloudTrail`
    /// - `AWS Service Event Via CloudTrail`
    ///
    /// [rule]: TODO
    Unknown {
        /// The raw details of the unknown event
        #[serde(flatten)]
        detail: HashMap<String, serde_json::Value>,
    },
}

#[cfg(any(test, feature = "integration-tests"))]
impl Default for CodeBuildEventDetail {
    fn default() -> Self {
        Self::Unknown {
            detail: Default::default(),
        }
    }
}

#[cfg(any(test, feature = "integration-tests"))]
#[derive(Eq, Copy, Clone, Debug, PartialEq)]
pub enum CodeBuildEventDetailVariant {
    Unknown,
    BuildPhaseChange,
    BuildStateChange,
}

#[cfg(any(test, feature = "integration-tests"))]
impl CodeBuildEventDetail {
    /// Utility function for making assertions about which
    /// variant a `CodeBuildEventDetail` is in tests
    pub fn variant(&self) -> CodeBuildEventDetailVariant {
        match self {
            Self::Unknown { .. } => CodeBuildEventDetailVariant::Unknown,
            Self::BuildPhaseChange { .. } => CodeBuildEventDetailVariant::BuildPhaseChange,
            Self::BuildStateChange { .. } => CodeBuildEventDetailVariant::BuildStateChange,
        }
    }
}

#[cfg(test)]
mod tests {
    use core::str::FromStr;

    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use serde::Deserialize;
    use serde_assert::{Deserializer, Token};

    use super::{BuildPhaseStatus, CodeBuildEvent, CodeBuildEventDetailVariant};

    /// Test that `CodeBuildEvent` messages can be
    /// properly deserialized from incoming events
    ///
    /// Note: this test is (currently) exclusively
    /// concerned with whether the `detail` entry
    /// is of the correct `CodeBuildEventDetail`
    /// variant or not. It does not care (or check)
    /// if the deserialized values match.
    #[rstest]
    #[case::build_phase_change(
       include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests",
            "/stubs",
            "/codebuild-events",
            "/single-build-phase-change.yaml"
        )),
      CodeBuildEventDetailVariant::BuildPhaseChange
    )]
    #[case::build_state_change(
       include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests",
            "/stubs",
            "/codebuild-events",
            "/single-build-state-change.yaml"
        )),
      CodeBuildEventDetailVariant::BuildStateChange
    )]
    fn test_codebuild_event_deserialization(
        #[case] data: &'static str,
        #[case] expected: CodeBuildEventDetailVariant,
    ) -> anyhow::Result<()> {
        let event = serde_yaml::from_str::<CodeBuildEvent>(data)?;

        assert_eq!(event.detail.variant(), expected);

        Ok(())
    }

    /// Test that the `serde` deserialization attributes are
    /// properly configured on the `BuildPhaseStatus` enum
    #[rstest]
    #[case("FAULT", BuildPhaseStatus::Fault)]
    #[case("FAILED", BuildPhaseStatus::Failed)]
    #[case("STOPPED", BuildPhaseStatus::Stopped)]
    #[case("TIMED_OUT", BuildPhaseStatus::TimedOut)]
    #[case("SUCCEEDED", BuildPhaseStatus::Succeeded)]
    #[case("IN_PROGRESS", BuildPhaseStatus::InProgress)]
    #[case("CLIENT_ERROR", BuildPhaseStatus::ClientError)]
    #[case(
        "SOMETHING_ELSE",
        BuildPhaseStatus::Unknown(String::from("SOMETHING_ELSE"))
    )]
    fn test_build_phase_status_deserialization(
        #[case] value: String,
        #[case] expected: BuildPhaseStatus,
    ) -> anyhow::Result<()> {
        let tokens: [Token; 1] = [Token::Str(value)];

        let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
        let result = BuildPhaseStatus::deserialize(&mut deserializer)?;

        assert_eq!(result, expected);

        Ok(())
    }

    /// Test that the `strum` deserialization attributes are
    /// properly configured on the `BuildPhaseStatus` enum
    #[rstest]
    #[case::fault(
        &["fault", "Fault", "FAULT"],
        BuildPhaseStatus::Fault,
    )]
    #[case::failed(
        &["error", "errored", "failed", "failure", "Failed", "FAILED"],
        BuildPhaseStatus::Failed,
    )]
    #[case::stopped(
        &["stopped", "Stopped", "STOPPED"],
        BuildPhaseStatus::Stopped,
    )]
    #[case::succeeded(
        &["success", "succeeded", "successful", "Succeeded",  "SUCCEEDED"],
        BuildPhaseStatus::Succeeded,
    )]
    #[case::unknown(
        &["SomethingElse"],
        BuildPhaseStatus::Unknown(String::from("SomethingElse")),
    )]
    #[case::timed_out(
        &[
          "TimedOut",
          "timed_out",
          "timed-out",
          "Timed_Out",
          "Timed-Out",
          "Timed Out",
          "TIMED_OUT",
          "TIMED-OUT",
          "TIMED OUT",
        ],
        BuildPhaseStatus::TimedOut,
    )]
    #[case::in_progress(
        &[
          "InProgress",
          "in_progress",
          "in-progress",
          "In_Progress",
          "In-Progress",
          "In Progress",
          "IN_PROGRESS",
          "IN-PROGRESS",
          "IN PROGRESS",
        ],
        BuildPhaseStatus::InProgress,
    )]
    #[case::client_error(
        &[
          "ClientError",
          "client_error",
          "client-error",
          "Client_Error",
          "Client-Error",
          "Client Error",
          "CLIENT_ERROR",
          "CLIENT-ERROR",
          "CLIENT ERROR",
        ],
        BuildPhaseStatus::ClientError,
    )]
    fn test_build_phase_status_from_string(
        #[case] values: &[&str],
        #[case] expected: BuildPhaseStatus,
    ) -> anyhow::Result<()> {
        let mut incorrect = Vec::new();
        let mut unparsable = Vec::new();

        for value in values {
            match BuildPhaseStatus::from_str(value) {
                Ok(parsed) => {
                    if parsed != expected {
                        incorrect.push((value, parsed));
                    }
                }
                Err(_) => {
                    unparsable.push(value);
                }
            }
        }

        assert_eq!(0, unparsable.len(), "unparsable values: {:?}", unparsable);
        assert_eq!(
            0,
            incorrect.len(),
            "incorrectly parsed values: {:?}",
            incorrect
        );

        Ok(())
    }
}
