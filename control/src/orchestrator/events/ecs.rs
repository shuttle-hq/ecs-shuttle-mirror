use std::{borrow::Cow, collections::HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use strum::{AsRefStr, Display as EnumDisplay, EnumString, IntoStaticStr};

use crate::state::types::{EcsDeploymentId, ProjectId};

#[cfg(feature = "local")]
const fn one_u64() -> u64 {
    1u64
}

pub(crate) mod extract {
    use std::str::FromStr;

    use serde::{
        de::{Deserializer, Error as DeserializeError, Unexpected},
        Deserialize,
    };

    use crate::state::types::ProjectId;

    use super::JsonValue;

    /// Extract the OCI image tag of the task's `runtime` container
    /// from an incoming ECS task state change event
    #[inline(always)]
    pub(crate) fn image_tag<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        /// A single entry in the `detail.containers` field
        /// of an incoming ECS task state change event
        #[derive(Debug, Deserialize)]
        struct EcsContainer {
            /// The container's human-readable name
            name: String,
            /// The OCI image running in the container
            image: String,
        }

        let Some(containers) = Vec::<EcsContainer>::deserialize(deserializer).ok() else {
            return Ok(None);
        };

        let image_tag = containers.into_iter().find_map(|container| {
            if container.name == "runtime" {
                Some(container.image)
            } else {
                None
            }
        });

        Ok(image_tag)
    }

    /// Extract the Shuttle-issued project id from an incoming
    /// ECS task state change event
    ///
    /// Note: currently, the id of an ECS task's associated Shuttle
    /// project actually appears in two places in incoming ECS task
    /// state change events:
    ///   - `detail.group` formatted as `service:{project id}`
    ///   - `detail.taskDefinitionArn` formatted as
    ///     `arn:aws:ecs:{region}:{account}:task-definition/{project id}:{task def version}`
    ///
    /// Ideally, we would use `detail.taskDefinitionArn` as the
    /// extraction source for `project_id. However, because `control`
    /// uses the task definition version as an integral part of
    /// determining event orderliness, the current implementation
    /// remaps `detail.taskDefinitionArn` as the `task_def_version`
    /// field of the [`EcsEventDetail::TaskStateChange`]  variant via
    /// serde's [alias](https://serde.rs/field-attrs.html#alias)
    /// attribute. Serde's derived deserialization behavior tries to
    /// be as efficient as possible, and so operates on a "first come,
    /// first served" basis when handling aliased or renamed fields,
    /// meaning that there's effectively no way to have the value
    /// of `taskDefinitionArn` passed to more than one field - it is
    /// *strictly* whichever field or alias serde finds first, the
    /// associated value is then considered "spoken for" and the
    /// deserializer will move on to the next key.
    ///
    /// The tl;dr here is that (*currently*), when `control` is
    /// setting up a project in ECS, we explicitly set the name
    /// of the created ECS service to the project's id. That in
    /// turn (conveniently) means that a task's Shuttle project
    /// id will always be the `group` name. If we change that in
    /// the future, this convenient deserialization shortcut will
    /// stop working. **If that happens**, it should be relatively
    /// easy to fix, it will just require a "full" implementation
    /// of [`serde::de::Deserialize`] for [`EcsEventDetail`],
    /// instead of being able to get away with (slightly) abusing
    /// serde's [`deserialize_with`] attribute.
    ///
    /// [`deserialize_with`]: https://serde.rs/field-attrs.html#deserialize_with
    #[inline(always)]
    pub(crate) fn project_id<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ProjectId, D::Error> {
        let task_group = String::deserialize(deserializer)?;

        match task_group.rsplit_once(':') {
            Some((_, project_id)) => match ProjectId::from_str(project_id) {
                Ok(project_id) => Ok(project_id),
                Err(_) => Err(DeserializeError::invalid_value(
                    Unexpected::Str(project_id),
                    &"expected a valid project id",
                )),
            },
            None => Err(DeserializeError::invalid_value(
                Unexpected::Str(task_group.as_ref()),
                &r#"expected a string value like "service:proj_{id}""#,
            )),
        }
    }

    /// Extract the ECS-tracked version number of the definition
    /// for the task referenced by an incoming ECS task state
    /// change event message
    ///
    /// AWS task definition ARNs have a known and stable format of:
    /// ```text
    /// arn:aws:ecs:{region}:{account id}:task-definition/{project id}:{task def id}
    /// ```
    ///
    /// See [`project_id`] for some of the context around how
    /// (and why) `control` uses the extracted task definition
    /// version number
    #[inline(always)]
    pub(crate) fn task_def_version<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<u64, D::Error> {
        let task_def_arn = String::deserialize(deserializer)?;

        match task_def_arn.rsplit_once(':') {
            Some((_, value)) => match value.parse::<u64>() {
                Ok(version) => Ok(version),
                Err(error) => Err(DeserializeError::invalid_value(
                    Unexpected::Other(value),
                    &error.to_string().as_ref(),
                )),
            },
            None => Err(DeserializeError::invalid_value(
                Unexpected::Str(task_def_arn.as_ref()),
                &r#"expected a string value like "arn:aws:ecs:{region}:{account id}:task-definition/{project id}:{task def version}""#,
            )),
        }
    }

    /// Extract the Shuttle-issued project id from the `resources`
    /// field of an incoming ECS deployment state change event
    ///
    /// AWS ECS service ARNs have a known and stable format of:
    /// ```text
    /// arn:aws:ecs:{region}:{account id}:service/{ecs cluster name}/{service name}
    /// ```
    ///
    /// See [`project_id`] for some of the context around how
    /// (and why) we are able to extract a Shuttle project id
    /// from the ARN of an ECS service
    #[inline(always)]
    pub(crate) fn project_id_from_resources_array(resources: Option<&JsonValue>) -> Option<&str> {
        if let JsonValue::String(service_arn) = match resources {
            Some(JsonValue::Array(resources)) if resources.len() == 1 => &resources[0],
            Some(JsonValue::Array(resources)) if 1 < resources.len() => {
                tracing::warn!(
                    ?resources,
                    "declining to extract project id from supplied resources array \
                    (expected exactly one service resource arn, but got {})",
                    resources.len()
                );
                &JsonValue::Null
            }
            _ => &JsonValue::Null,
        } {
            service_arn.split('/').next_back()
        } else {
            None
        }
    }

    #[cfg(test)]
    mod tests {
        use pretty_assertions::assert_eq;
        use rstest::rstest;
        use serde_assert::{Deserializer, Token};

        use crate::state::types::ProjectId;

        use super::JsonValue;

        /// Test that the `project_id` utility returns the expected value
        /// when the supplied input is a valid `startedBy` value from an
        /// ECS task state change event message
        #[rstest]
        fn test_valid_project_id() -> anyhow::Result<()> {
            let project_id = "proj_0000000000000000000";
            let tokens: [Token; 1] = [Token::Str(format!("service:{project_id}"))];

            let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
            let result: ProjectId = super::project_id(&mut deserializer)?;

            assert_eq!(result.as_ref(), project_id);

            Ok(())
        }

        /// Test that the `project_id` utility returns the expected error
        /// when the supplied input is *not* a valid `startedBy` value from
        /// an ECS task state change event message
        #[rstest]
        fn test_invalid_project_id() -> anyhow::Result<()> {
            let tokens: [Token; 1] = [Token::U64(1234567890)];

            let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
            let result = super::project_id(&mut deserializer);

            assert!(
                result.as_ref().is_err(),
                "expected an error, but got: {result:?}"
            );

            Ok(())
        }

        /// Test that the `task_def_version` utility returns the expected
        /// value when the supplied input is a valid ECS task definition ARN
        #[rstest]
        fn test_valid_task_def_version() -> anyhow::Result<()> {
            let task_def_version = 5;
            let tokens: [Token; 1] = [Token::Str(format!(
                "arn:aws:ecs:eu-west-2:000000000000:task-definition/some-project-id:{task_def_version}"
            ))];

            let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
            let result: u64 = super::task_def_version(&mut deserializer)?;

            assert_eq!(result, task_def_version);

            Ok(())
        }

        /// Test that the `task_def_version` utility returns the expected error
        /// when the supplied input is *not* a valid ECS task definition ARN
        #[rstest]
        fn test_invalid_task_def_version() -> anyhow::Result<()> {
            let tokens: [Token; 1] = [Token::U64(10)];

            let mut deserializer = Deserializer::builder(tokens).self_describing(true).build();
            let result = super::project_id(&mut deserializer);

            assert!(
                result.as_ref().is_err(),
                "expected an error, but got: {result:?}"
            );

            Ok(())
        }

        /// Test that the `project_id_from_resources_array` utility
        /// returns the expected value for a given input
        #[rstest]
        #[case::no_resources(None, None)]
        #[case::empty_resources(Some(Vec::new()), None)]
        #[case::single_resource(
            Some(vec![
                "arn:aws:ecs:eu-west-2:000000000000:task/some-fargate-cluster/39ccf6d5b7cf4ae59787b817ec872e06",
            ]),
            Some("39ccf6d5b7cf4ae59787b817ec872e06"),
        )]
        #[case::multiple_resources(
            Some(vec![
                "arn:aws:ecs:eu-west-2:000000000000:task/some-fargate-cluster/a4c071f3b85571a1ea9a278bad65f6f2",
                "arn:aws:ecs:eu-west-2:000000000000:task/some-fargate-cluster/57e9d89723cee8623750314c2bb71c15",
                "arn:aws:ecs:eu-west-2:000000000000:task/some-fargate-cluster/f8d52af96812144ad4e6be05f9e3918e",
            ]),
            None,
        )]
        fn test_project_id_from_resources_array(
            #[case] resources: Option<Vec<&str>>,
            #[case] expected: Option<&str>,
        ) {
            let resources = resources.map(|value| {
                JsonValue::Array(
                    value
                        .into_iter()
                        .map(|entry| JsonValue::String(entry.to_string()))
                        .collect(),
                )
            });
            let result = super::project_id_from_resources_array(resources.as_ref());

            assert_eq!(result, expected)
        }
    }
}

/// An ECS state change event
/// [ref](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_cwe_events.html)

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(any(test, feature = "integration-tests"), derive(Eq, PartialEq))]
pub struct EcsEvent {
    /// A unique identifier for the event
    ///
    /// Note: these appear to be UUIDv4 strings
    /// and while we can probably rely on them
    /// to be unique *by value*, we explicitly
    /// cannot rely on them to be unique within
    /// the context of an "event set". Per the
    /// AWS [docs]:
    ///
    /// ```text
    /// ECS sends events on an at least once basis.
    /// This means you might receive multiple copies
    /// of a given event. Additionally, events may
    /// not be delivered to your event listeners in
    /// the order in which the events occurred.
    /// ```
    ///
    /// [docs]: https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_cwet_handling.html
    pub id: String,

    /// The [RFC 3339] formatted timestamp of *Something™*
    ///
    /// Note: Nowhere in the AWS docs does it specify
    /// what this timestamp it *actually* taken from,
    /// is related to, or originates from. It could be
    /// when the event being reported actually occurred,
    /// it could be when EventBridge actually received
    /// the event from ECS, or it could be when EventBridge
    /// actually sent the message to whatever target the
    /// matching rule has configured.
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
    /// the resource the event refers to
    pub detail: EcsEventDetail,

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
    pub ignored: HashMap<String, JsonValue>,
}

impl EcsEvent {
    pub fn detail_type(&self) -> Cow<'_, str> {
        Cow::Borrowed(
            {
                match &self.detail {
                    EcsEventDetail::TaskStateChange { .. }
                    | EcsEventDetail::DeploymentStateChange { .. } => {
                        // for recognized event types, the `detail-type` key will
                        // have been flattened into the `ignored` field
                        self.ignored.get("detail-type")
                    }
                    EcsEventDetail::Unknown { detail } => {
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

#[cfg_attr(doc, aquamarine::aquamarine)]
/// The possible states an ECS task
/// can be in or transitioning towards
///
/// Note: the AWS docs do not explain or really
/// even mention what each of the possible task
/// state values actually means or how/when a
/// task goes from one to another.
///
/// From **observed behavior** however, there
/// *is* a specific order in which task states are
/// allowed to transition and state transitions
/// within a given event set should always be
/// unidirectional and follow this ordering:
///
/// ```mermaid
/// flowchart LR
///   PROVISIONING --> PENDING
///   PENDING --> ACTIVATING
///   ACTIVATING --> RUNNING
///   RUNNING --> DEACTIVATING
///   DEACTIVATING --> STOPPING
///   STOPPING --> DEPROVISIONING
///   DEPROVISIONING --> STOPPED
///   STOPPED --> PROVISIONING
/// ```
#[derive(
    Eq,
    Copy,
    Clone,
    Debug,
    PartialEq,
    AsRefStr,
    EnumString,
    EnumDisplay,
    Deserialize,
    IntoStaticStr,
    Serialize,
    Hash,
)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum EcsTaskState {
    /// The task's various connections and attachments
    /// have been prepared and the task is now being
    /// scheduled for execution
    #[strum(serialize = "pending", serialize = "Pending")]
    Pending,

    /// The task has been started, has reported
    /// readiness and is currently executing
    #[strum(serialize = "running", serialize = "Running")]
    Running,

    /// The task has either completed executing,
    /// or was killed due to failing its health
    /// check(s), etc...
    #[strum(serialize = "stopped", serialize = "Stopped")]
    Stopped,

    /// The task has completed shutdown (graceful
    /// or otherwise) and is being scheduled for
    /// tear down / clean up operations
    #[strum(serialize = "stopping", serialize = "Stopping")]
    Stopping,

    /// The task has been scheduled, but it has
    /// not yet started (or more likely it hasn't
    /// reported healthiness/readiness yet)
    #[strum(serialize = "activating", serialize = "Activating")]
    Activating,

    /// The task has been sent SIGHALT and is
    /// in the process of graceful shutdown
    #[strum(serialize = "deactivating", serialize = "Deactivating")]
    Deactivating,

    /// The task is being scheduled for execution
    /// and its various connections and attachments
    /// are being created or prepared
    #[strum(serialize = "provisioning", serialize = "Provisioning")]
    Provisioning,

    /// The task's various connections and attachments
    /// are in the process of being cleaned up
    #[strum(serialize = "deprovisioning", serialize = "Deprovisioning")]
    Deprovisioning,
}

#[cfg_attr(doc, aquamarine::aquamarine)]
/// The possible states an ECS deployment
/// can be in or transitioning towards
///
/// Note: Like [EcsTaskState] values, the AWS docs
/// do not give much detail about what the possible
/// deployment state values mean or how they related
/// to one another.
///
/// From **observed behavior** however, there *is*
/// a specific order in which deployment states will
/// transition between one other, and they will generally
/// follow one of two "paths":
///
/// #### The happy path
/// ```mermaid
/// flowchart LR
///   SERVICE_DEPLOYMENT_IN_PROGRESS -- 😁 --> SERVICE_DEPLOYMENT_COMPLETED
/// ```
///
/// #### The unhappy path
/// ```mermaid
/// flowchart LR
///   SERVICE_DEPLOYMENT_IN_PROGRESS -- 💥 --> SERVICE_DEPLOYMENT_FAILED
///   SERVICE_DEPLOYMENT_FAILED -- retry --> SERVICE_DEPLOYMENT_IN_PROGRESS
/// ```
///
/// Failed service deployments will retry, emitting
/// a new pair of `IN_PROGRESS` and `COMPLETED` or
/// `FAILED` for each retry attempt up to the service's
/// configured retry limit.
#[derive(
    Eq,
    Copy,
    Clone,
    Debug,
    PartialEq,
    AsRefStr,
    EnumString,
    EnumDisplay,
    Deserialize,
    IntoStaticStr,
    Serialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE", ascii_case_insensitive)]
pub enum EcsDeploymentState {
    /// The service deployment has failed.
    ///
    /// Note: This event is sent for services with
    /// deployment circuit breaker logic turned on.
    #[serde(alias = "SERVICE_DEPLOYMENT_FAILED")]
    #[strum(serialize = "failed", serialize = "Failed")]
    Failed,

    /// The service deployment has completed.
    ///
    /// Note: This event is sent once a service
    /// reaches a steady state after a deployment.
    #[serde(alias = "SERVICE_DEPLOYMENT_COMPLETED")]
    #[strum(serialize = "completed", serialize = "Completed")]
    Completed,

    /// The service deployment is in progress.
    ///
    /// Note: This event is sent for both initial
    /// deployments and rollback deployments.
    #[serde(alias = "SERVICE_DEPLOYMENT_IN_PROGRESS")]
    #[strum(
        serialize = "in_progress",
        serialize = "InProgress",
        serialize = "IN_PROGRESS"
    )]
    InProgress,
}

/// Indicates the "type" of event that affected or
/// was emitted by an ECS service deployment.
///
/// Note: The AWS [docs] explicit use the term
/// "event type", but in practical reality these
/// values functionally serve the same purpose as
/// logging levels and can largely be thought of,
/// treated, and used the same way.
///
/// [docs]: https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_service_deployment_events.html
#[derive(
    Eq, Copy, Clone, Debug, PartialEq, AsRefStr, EnumString, EnumDisplay, Deserialize, IntoStaticStr,
)]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE", ascii_case_insensitive)]
pub enum EcsDeploymentEventType {
    /// Indicates that the associated event should be
    /// treated as a simple notification that something
    /// happened, but that whatever it was is normal
    /// and expected. I.E. a "nothing is wrong, just
    /// letting you know" message.
    #[strum(serialize = "info", serialize = "Info")]
    Info,

    /// Indicates that underlying cause of the associated
    /// event was abnormal or otherwise unexpected, and
    /// should be treated as notification that something
    /// has not gone according to plan. I.E. "just a quick
    /// heads up, I smell smoke and this building seems
    /// disconcertingly flammable. If no one is making
    /// toast poorly, you should probably GT*O. So...
    /// I guess check on the toaster?"
    #[strum(serialize = "error", serialize = "Error")]
    Error,
}

/// The [`detail`](EcsEvent) field
/// of an ECS state change event
#[derive(Eq, Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum EcsEventDetail {
    /// The details of a change in the real-world
    /// state of an ECS service deployment [ref]
    ///
    /// [ref]: https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_service_deployment_events.html
    #[serde(rename_all = "camelCase")]
    DeploymentStateChange {
        /// The human-readable explanation of the
        /// underlying cause / reason for the event
        /// being emitted by ECS
        reason: String,

        /// The programmatic "name" of the event
        ///
        /// Note: The AWS docs (again) explain
        /// essentially *nothing* about this field.
        ///
        /// From ***observed behavior***, these
        /// values are less "event name" and more
        /// "what happened/is about to happen".
        ///
        /// For example, `SERVICE_DEPLOYMENT_IN_PROGRESS`
        /// pretty clearly indicates that the
        /// associated service kicked off a
        /// deployment and ECS doesn't know if
        /// it's succeeded or failed.
        event_name: EcsDeploymentState,

        /// The relative "severity" of the event
        /// in question
        event_type: EcsDeploymentEventType,

        /// The [RFC 3339] formatted timestamp of *Something™*
        ///
        /// Note: As with the top-level [`time`][EcsEvent]
        /// field, the AWS docs are effectively devoid of any
        /// real explanation of *what* got updated here.
        ///
        /// From ***observed behavior** though, it appears
        /// that this may be the timestamp of when the event's
        /// root cause mutated the definition or state of the
        /// associated ECS service, thereby causing the event
        /// to be emitted.
        ///
        /// <div class="warning">
        ///
        /// #### Warning
        /// This field appears to use a different precision level
        /// from the top level `time`, including fractional seconds
        /// where the `time` field appears to truncate or simply
        /// not include them. In common strftime format, the
        /// difference is:
        ///
        /// | top-level `time` field   | `detail.updateAt` field  |
        /// | :---------------------: | :---------------------: |
        /// | `%Y-%m-%dT%H:%M:S%Z`    | `%Y-%m-%dT%H:%M:S.%f%Z` |
        ///
        /// The difference may matter, for instance when debugging
        /// or trying to order events in a set. The presence of
        /// fractional seconds in `updated_at` can throw off
        /// comparisons against values from the top-level `time`
        /// field.
        ///
        /// </div>
        /// <br/>
        ///
        /// [RFC 3339]: https://datatracker.ietf.org/doc/html/rfc3339
        updated_at: DateTime<Utc>,

        /// The unique, ECS-issued identifier for the deployment
        /// the event references
        deployment_id: EcsDeploymentId,
    },

    /// The details of a change in the real-world state
    /// of a specific task bound to an ECS service [ref]
    ///
    /// [ref]: https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_task_events.html
    TaskStateChange(TaskStateChangeDetail),

    /// Details of a currently ignored or unused
    /// event type. In theory, we shouldn't ever
    /// see this variant contructed while running
    /// in production due to the EventBridge [rule]
    /// filtering out any event that isn't either a
    /// task or deployment state change. The variant
    /// is defined for the sake of completeness, and
    /// to ease future development in the event it
    /// becomes necessary or advantageous to react
    /// to them, AWS introduces new event types,
    /// etc ...
    ///
    /// Currently unused/ignored event types:
    /// - `ECS Service Action` - could be useful, but they are only associated with ECS services,
    ///   not deployments or tasks.
    /// - `ECS Container Instance State Change` - pertain to ECS on EC2, not relevant for Fargate.
    ///
    /// [rule]: https://github.com/shuttle-hq/shuttle-infra/blob/71f95195135557c2e08d291ba03210a127c99ee5/terraform/layers/workloads/internal-services/lambdas.tf#L61
    Unknown {
        /// The raw details of the unknown event
        #[serde(flatten)]
        detail: HashMap<String, JsonValue>,
    },
}

#[derive(Eq, Clone, Debug, PartialEq, Deserialize)]
pub struct TaskStateChangeDetail {
    /// (Functionally), the sequential index of the received
    /// event with respect to the task the event pertains to.
    ///
    /// Per the AWS docs:
    /// > The version field in the detail object of an event
    /// > describes the version of the associated resource.
    /// > Each time a resource changes state, this version
    /// > is incremented.
    #[cfg_attr(feature = "local", serde(default = "one_u64"))]
    pub version: u64,

    /// The task's unique identifier
    #[serde(alias = "taskArn")]
    pub task_arn: String,

    /// The OCI image tag of the task's `runtime` container
    #[serde(alias = "containers", deserialize_with = "extract::image_tag")]
    pub image_tag: Option<String>,

    /// The internal identifier of the Shuttle
    /// project that the task belongs to
    #[serde(alias = "group", deserialize_with = "extract::project_id")]
    pub project_id: ProjectId,

    /// The AWS ARN of the ECS cluster the task
    /// is running on / deployed to
    #[serde(alias = "clusterArn")]
    pub cluster_arn: String,

    /// The most recent state the task was known
    /// by ECS to actually be in
    ///
    /// Note: There is an important distinction between
    /// "current state in ECS at this very moment", and
    /// "last known state". Namely, ECS events represent
    /// *a* moment in time, not necessarily the *current*
    /// moment in time.
    #[serde(alias = "lastStatus")]
    pub last_status: EcsTaskState,

    /// The state that ECS has thinks the task
    /// *should* be in
    ///
    /// Note: The `desired_status` field is intended to
    /// be evaluated in conjunction with `last_status`.
    /// Together, the represent ECS's image of what the
    /// task's state *is* and what it is *supposed* to
    /// be. Critically though, task state change events
    /// represent *a moment in time*, meaning that it
    /// would be most accurate to think of the two values
    /// not as "what it is" and "what it should be", but
    /// "what was it *the last time ECS checked*", and
    /// "what did ECS think it was supposed to be *at
    /// the time*".
    ///
    /// The distinction is subtle, but can cause a real
    /// headache when trying to reason about ordering.
    #[serde(alias = "desiredStatus")]
    pub desired_status: EcsTaskState,

    /// The ECS-issued identifier for the deployment the task was launched by.
    #[serde(alias = "startedBy")]
    pub deployment_id: EcsDeploymentId,

    /// The time the task was started.
    #[serde(alias = "startedAt")]
    pub started_at: Option<DateTime<Utc>>,

    /// The time the task started stopping.
    #[serde(alias = "stoppingAt")]
    pub stopping_at: Option<DateTime<Utc>>,

    /// The time the task was stopped.
    #[serde(alias = "stoppedAt")]
    pub stopped_at: Option<DateTime<Utc>>,

    /// The reason the task was stopped.
    #[serde(alias = "stoppedReason")]
    pub stopped_reason: Option<String>,

    /// The stop code for the task.
    #[serde(alias = "stopCode")]
    pub stop_code: Option<String>,

    /// The version of the task definition in ECS
    /// *at the time the event occurred*.
    ///
    /// Note: as mentioned above, and likely repeatedly
    /// below, the value of `version` will always be
    /// monotonically increasing for each event emitted
    /// for any given task, *as long as nothing has
    /// happened that would change the task id* **_or_**
    /// *the task definition*. If either of those two
    /// values change, the "counter" starts over again
    /// from 1 because (critically) whatever it was
    /// *created a new task* and we are therefore no
    /// longer talking about the same "resource".
    #[serde(
        alias = "taskDefinitionArn",
        deserialize_with = "extract::task_def_version"
    )]
    pub task_def_version: u64,
}

#[cfg(test)]
mod tests {
    use std::{fmt::Debug, str::FromStr};

    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use crate::{orchestrator::events::ecs::TaskStateChangeDetail, state::types::ProjectId};

    use super::{
        DateTime, EcsDeploymentEventType, EcsDeploymentId, EcsDeploymentState, EcsEvent,
        EcsEventDetail, EcsTaskState, HashMap, JsonValue, Utc,
    };

    /// Test that de/serialization to and from the variants of the
    /// various ECS-specific enums is both casing-permissive and accurate
    ///
    /// Note: this really only affects round-tripping to and from the db,
    /// but it's casing is (currently) important in one critical code path
    /// so this test provides at least *some* kind of guard rail.
    #[rstest]
    #[case::task_pending(EcsTaskState::Pending, vec!["pending", "Pending", "PENDING"])]
    #[case::task_running(EcsTaskState::Running, vec!["running", "Running", "RUNNING"])]
    #[case::task_stopped(EcsTaskState::Stopped, vec!["stopped", "Stopped", "STOPPED"])]
    #[case::task_stopping(EcsTaskState::Stopping, vec!["stopping", "Stopping", "STOPPING"])]
    #[case::task_activating(EcsTaskState::Activating, vec!["activating", "Activating", "ACTIVATING"])]
    #[case::task_deactivating(EcsTaskState::Deactivating, vec!["deactivating", "Deactivating", "DEACTIVATING"])]
    #[case::task_provisioning(EcsTaskState::Provisioning, vec!["provisioning", "Provisioning", "PROVISIONING"])]
    #[case::task_deprovisioning(EcsTaskState::Deprovisioning, vec!["deprovisioning", "Deprovisioning", "DEPROVISIONING"])]
    #[case::deployment_failed(EcsDeploymentState::Failed, vec!["failed", "Failed", "FAILED"])]
    #[case::deployment_completed(EcsDeploymentState::Completed, vec!["completed", "Completed", "COMPLETED"])]
    #[case::deployment_in_progress(EcsDeploymentState::InProgress, vec!["in_progress", "InProgress", "In_Progress", "IN_PROGRESS"])]
    #[case::event_level_info(EcsDeploymentEventType::Info, vec!["info", "Info", "INFO"])]
    #[case::event_level_error(EcsDeploymentEventType::Error, vec!["error", "Error", "ERROR"])]
    fn enums_permissive_round_trip<EcsEnum: Debug + ToString + FromStr + PartialEq>(
        #[case] expected: EcsEnum,
        #[case] values: Vec<&str>,
    ) {
        let mut unparsable = vec![];

        for candidate in values {
            match EcsEnum::from_str(candidate) {
                Err(_) => unparsable.push(candidate),
                Ok(parsed) => {
                    assert_eq!(
                        parsed, expected,
                        "incorrectly parsed value: [candidate={:#?}, parsed={:#?}, expected={:#?}]",
                        candidate, parsed, expected,
                    );
                }
            };
        }

        assert_eq!(
            unparsable.len(),
            0,
            r#"unparsable candidates for {:?} variant: {:?}"#,
            expected,
            unparsable,
        )
    }

    /// Test that minimal/trivial examples of incoming
    /// `EcsEvent` messages are deserialized as expected
    ///
    /// Note: These examples are taken directly from the AWS
    /// docs, and are intended to serve as a basic guardrail
    /// against future changes to the `EcsEventDetail` struct
    /// that might break compatibility with the "official"
    /// examples
    #[rstest]
    #[case::service_action(
      r#"{
        "version": "0",
        "id": "af3c496d-f4a8-65d1-70f4-a69d52e9b584",
        "detail-type": "ECS Service Action",
        "source": "aws.ecs",
        "account": "111122223333",
        "time": "2019-11-19T19:27:22Z",
        "region": "us-west-2",
        "resources": [
            "arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"
        ],
        "detail": {
            "eventType": "INFO",
            "eventName": "SERVICE_STEADY_STATE",
            "clusterArn": "arn:aws:ecs:us-west-2:111122223333:cluster/default",
            "createdAt": "2019-11-19T19:27:22.695Z"
        }
      }"#,
      EcsEvent {
        id: String::from("af3c496d-f4a8-65d1-70f4-a69d52e9b584"),
        time: DateTime::<Utc>::from_str("2019-11-19T19:27:22Z")?,
        detail: EcsEventDetail::Unknown {
            detail: HashMap::from([
                (
                    String::from("eventType"),
                    JsonValue::String(String::from("INFO")),
                ),
                (
                    String::from("eventName"),
                    JsonValue::String(String::from("SERVICE_STEADY_STATE")),
                ),
                (
                    String::from("createdAt"),
                    JsonValue::String(String::from("2019-11-19T19:27:22.695Z")),
                ),
                (
                    String::from("clusterArn"),
                    JsonValue::String(String::from("arn:aws:ecs:us-west-2:111122223333:cluster/default")),
                )
            ]),
        },
        ignored: HashMap::from([
            (
                String::from("version"),
                JsonValue::String(String::from("0")),
            ),
            (
                String::from("source"),
                JsonValue::String(String::from("aws.ecs")),
            ),
            (
                String::from("account"),
                JsonValue::String(String::from("111122223333")),
            ),
            (
                String::from("region"),
                JsonValue::String(String::from("us-west-2")),
            ),
            (
                String::from("detail-type"),
                JsonValue::String(String::from("ECS Service Action")),
            ),
            (
                String::from("resources"),
                JsonValue::Array(vec![JsonValue::String(String::from("arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"))]),
            ),
        ]),
      })]
    // These events pertain to ECS on EC2 instances, which we are not currently watching for in
    // EventBridge.
    #[case::container_instance_state_change(
      r#"{
        "version": "0",
        "id": "8952ba83-7be2-4ab5-9c32-6687532d15a2",
        "detail-type": "ECS Container Instance State Change",
        "source": "aws.ecs",
        "account": "111122223333",
        "time": "2016-12-06T16:41:06Z",
        "region": "us-east-1",
        "resources": [
          "arn:aws:ecs:us-east-1:111122223333:container-instance/b54a2a04-046f-4331-9d74-3f6d7f6ca315"
        ],
        "detail": {
          "clusterArn": "arn:aws:ecs:us-east-1:111122223333:cluster/default",
          "containerInstanceArn": "arn:aws:ecs:us-east-1:111122223333:container-instance/b54a2a04-046f-4331-9d74-3f6d7f6ca315",
          "status": "ACTIVE",
          "updatedAt": "2016-12-06T16:41:06.991Z"
        }
      }"#,
      EcsEvent {
        id: String::from("8952ba83-7be2-4ab5-9c32-6687532d15a2"),
        time: DateTime::<Utc>::from_str("2016-12-06T16:41:06Z")?,
        detail: EcsEventDetail::Unknown {
            detail: HashMap::from([
                (
                    String::from("status"),
                    JsonValue::String(String::from("ACTIVE")),
                ),
                (
                    String::from("updatedAt"),
                    JsonValue::String(String::from("2016-12-06T16:41:06.991Z")),
                ),
                (
                    String::from("clusterArn"),
                    JsonValue::String(String::from("arn:aws:ecs:us-east-1:111122223333:cluster/default")),
                ),
                (
                    String::from("containerInstanceArn"),
                    JsonValue::String(String::from("arn:aws:ecs:us-east-1:111122223333:container-instance/b54a2a04-046f-4331-9d74-3f6d7f6ca315")),
                )
            ]),
        },
        ignored: HashMap::from([
            (
                String::from("version"),
                JsonValue::String(String::from("0")),
            ),
            (
                String::from("source"),
                JsonValue::String(String::from("aws.ecs")),
            ),
            (
                String::from("account"),
                JsonValue::String(String::from("111122223333")),
            ),
            (
                String::from("region"),
                JsonValue::String(String::from("us-east-1")),
            ),
            (
                String::from("detail-type"),
                JsonValue::String(String::from("ECS Container Instance State Change")),
            ),
            (
                String::from("resources"),
                JsonValue::Array(vec![JsonValue::String(String::from("arn:aws:ecs:us-east-1:111122223333:container-instance/b54a2a04-046f-4331-9d74-3f6d7f6ca315"))]),
            ),
        ]),
      })]
    #[case::deployment_state_change(
      r#"{
         "version": "0",
         "id": "eee06029-d41f-40d3-a19c-c6dcd19c22b5",
         "detail-type": "ECS Deployment State Change",
         "source": "aws.ecs",
         "account": "111122223333",
         "time": "2020-05-23T12:31:14Z",
         "region": "us-west-2",
         "resources": [
              "arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"
         ],
         "detail": {
              "eventType": "INFO",
              "eventName": "SERVICE_DEPLOYMENT_IN_PROGRESS",
              "deploymentId": "ecs-svc/123",
              "updatedAt": "2020-05-23T11:11:11Z",
              "reason": "ECS deployment circuit breaker: rolling back to deploymentId deploymentID."
         }
      }"#,
      EcsEvent {
        id: String::from("eee06029-d41f-40d3-a19c-c6dcd19c22b5"),
        time: DateTime::<Utc>::from_str("2020-05-23T12:31:14Z")?,
        detail: EcsEventDetail::DeploymentStateChange {
            event_name: EcsDeploymentState::InProgress,
            event_type: EcsDeploymentEventType::Info,
            updated_at: DateTime::<Utc>::from_str("2020-05-23T11:11:11Z")?,
            deployment_id: EcsDeploymentId::from_str("ecs-svc/123")?,
            reason: String::from(
                "ECS deployment circuit breaker: rolling back to deploymentId deploymentID.",
            )
        },
        ignored: HashMap::from([
            (
                String::from("version"),
                JsonValue::String(String::from("0")),
            ),
            (
                String::from("source"),
                JsonValue::String(String::from("aws.ecs")),
            ),
            (
                String::from("account"),
                JsonValue::String(String::from("111122223333")),
            ),
            (
                String::from("region"),
                JsonValue::String(String::from("us-west-2")),
            ),
            (
                String::from("detail-type"),
                JsonValue::String(String::from("ECS Deployment State Change")),
            ),
            (
                String::from("resources"),
                JsonValue::Array(vec![JsonValue::String(String::from("arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"))]),
            ),
        ]),
      })]
    #[case::task_state_change(
      // Note: this is *not* the "complete" message as it comes
      // from EventBridge. Several currently unused fields have
      // been omitted for brevity. The fields `group`, `startedBy`,
      // and `taskDefinitionArn` have been explicitly altered to
      // match the current shuttle-specific pattern of project-based
      // service and deployment naming
      r#"{
        "version": "0",
        "id": "3317b2af-7005-947d-b652-f55e762e571a",
        "detail-type": "ECS Task State Change",
        "source": "aws.ecs",
        "account": "111122223333",
        "time": "2020-01-23T17:57:58Z",
        "region": "us-west-2",
        "resources": [
            "arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad"
        ],
        "detail": {
            "clusterArn": "arn:aws:ecs:us-west-2:111122223333:cluster/FargateCluster",
            "createdAt": "2020-01-23T17:57:34.402Z",
            "desiredStatus": "RUNNING",
            "group": "service:proj_01J5AYYKX1WZX51F8GBTH269XB",
            "lastStatus": "PENDING",
            "startedBy": "ecs-svc/9380988897570404456",
            "taskArn": "arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad",
            "taskDefinitionArn": "arn:aws:ecs:eu-west-2:111122223333:task-definition/proj_01J5AYYKX1WZX51F8GBTH269XB:3",
            "version": 4,
            "containers": [
              {
                "name": "runtime",
                "image": "111122223333.dkr.ecr.eu-west-2.amazonaws.com/proj_01J5AYYKX1WZX51F8GBTH269XB:bld_latest"
              }
            ]
        }
      }"#,
      EcsEvent {
        id: String::from("3317b2af-7005-947d-b652-f55e762e571a"),
        time: DateTime::<Utc>::from_str("2020-01-23T17:57:58Z")?,
        detail: EcsEventDetail::TaskStateChange(TaskStateChangeDetail {
            version: 4,
            task_def_version: 3,
            last_status: EcsTaskState::Pending,
            desired_status: EcsTaskState::Running,
            task_arn: String::from("arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad"),
            project_id: ProjectId::from_str("proj_01J5AYYKX1WZX51F8GBTH269XB").unwrap(),
            deployment_id: EcsDeploymentId::from_str("ecs-svc/9380988897570404456")?,
            cluster_arn: String::from("arn:aws:ecs:us-west-2:111122223333:cluster/FargateCluster"),
            image_tag: Some(String::from("111122223333.dkr.ecr.eu-west-2.amazonaws.com/proj_01J5AYYKX1WZX51F8GBTH269XB:bld_latest")),
            started_at: None,
            stopping_at: None,
            stopped_at: None,
            stopped_reason: None,
            stop_code: None,
        }),
        ignored: HashMap::from([
            (
                String::from("version"),
                JsonValue::String(String::from("0")),
            ),
            (
                String::from("source"),
                JsonValue::String(String::from("aws.ecs")),
            ),
            (
                String::from("account"),
                JsonValue::String(String::from("111122223333")),
            ),
            (
                String::from("region"),
                JsonValue::String(String::from("us-west-2")),
            ),
            (
                String::from("detail-type"),
                JsonValue::String(String::from("ECS Task State Change")),
            ),
            (
                String::from("resources"),
                JsonValue::Array(vec![JsonValue::String(String::from("arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad"))]),
            ),
        ]),
      })]
    fn event_message_deserialization(
        #[case] message: &'static str,
        #[case] expected: EcsEvent,
    ) -> anyhow::Result<()> {
        let deserialized = serde_json::from_str::<EcsEvent>(message)?;

        assert_eq!(deserialized, expected);

        Ok(())
    }
}
