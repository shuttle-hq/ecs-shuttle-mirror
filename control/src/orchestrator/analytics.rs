use std::{collections::HashMap, fmt::Display, str::FromStr};

use aws_sdk_s3::{operation::get_object::GetObjectError, primitives::ByteStreamError};
use chrono::NaiveDate;
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use shuttle_common::models::{
    error::ApiError,
    project::{ProjectUsageBuild, ProjectUsageDaily, ProjectUsageResponse, ProjectUsageVCPU},
    user::{
        UserBillingCycle, UserOverviewResponse, UserUsageCustomDomains, UserUsageProjects,
        UserUsageResponse, UserUsageTeamMembers,
    },
};
use tracing::{instrument, Span};

use crate::state::{
    types::{ProjectId, UserId},
    users::User,
};

#[derive(thiserror::Error, Debug)]
pub enum AnalyticsError {
    #[error(transparent)]
    Wire(#[from] ByteStreamError),
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    #[error(transparent)]
    Aws(#[from] Box<aws_sdk_s3::error::SdkError<GetObjectError>>),
    #[error("No data found for user: {0}")]
    NotFound(String),
}

impl From<AnalyticsError> for ApiError {
    fn from(error: AnalyticsError) -> Self {
        let msg = "Failed to interact with the analytics subsystem";
        match error {
            AnalyticsError::Wire(error) => ApiError::internal_safe(msg, error),
            AnalyticsError::Serde(error) => ApiError::internal_safe(msg, error),
            AnalyticsError::Aws(error) => ApiError::internal_safe(msg, error),
            AnalyticsError::NotFound(_) => ApiError::not_found(error),
        }
    }
}

fn string_to_num<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    <T as std::str::FromStr>::Err: Display,
{
    let s = String::deserialize(deserializer)?;
    s.parse::<T>().map_err(serde::de::Error::custom)
}

/// Model used to deserialize the output.json file from the user_project_combined object of the
/// materialized analytics bucket.
#[derive(Debug, Deserialize, PartialEq)]
pub struct UserProjectCombined {
    pub aggregate: UserProjectCombinedAggregate,
    pub daily: Vec<UserProjectCombinedDaily>,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct UserProjectCombinedAggregate {
    pub billing_cycle_end_date: NaiveDate,
    pub billing_cycle_start_date: NaiveDate,
    #[serde(deserialize_with = "string_to_num")]
    pub total_build_minutes: u32,
    #[serde(deserialize_with = "string_to_num")]
    pub total_reserved_vcpu_hours: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub total_billable_vcpu_hours: f32,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct UserProjectCombinedDaily {
    #[serde(deserialize_with = "string_to_num")]
    pub avg_cpu_utilised: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub avg_mem_utilised: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub billable_vcpu_hours: f32,
    pub billing_cycle_end_date: NaiveDate,
    pub billing_cycle_start_date: NaiveDate,
    #[serde(deserialize_with = "string_to_num")]
    pub build_minutes: u32,
    pub isodate: NaiveDate,
    #[serde(deserialize_with = "string_to_num")]
    pub max_cpu_reserved: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub max_mem_reserved: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub min_cpu_reserved: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub min_mem_reserved: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub network_egress_bytes: f64,
    #[serde(deserialize_with = "string_to_num")]
    pub network_ingress_bytes: f64,
    #[serde(deserialize_with = "string_to_num")]
    pub reserved_vcpu_hours: f32,
    #[serde(deserialize_with = "string_to_num")]
    pub runtime_minutes: u32,
}

/// Model used to deserialize the output.json file from the user_overview object of the
/// materialized analytics bucket.
#[derive(Debug, Deserialize, PartialEq, Clone)]
pub struct UserOverview {
    pub proj_overview: UserOverviewData,
}

#[derive(Debug, Deserialize, PartialEq, Clone)]
pub struct UserOverviewData {
    pub billing_cycle_end_date: NaiveDate,
    pub billing_cycle_start_date: NaiveDate,
    #[serde(deserialize_with = "string_to_num")]
    pub custom_domain_count: u32,
    #[serde(deserialize_with = "string_to_num")]
    pub project_count: u32,
    #[serde(deserialize_with = "string_to_num")]
    pub team_memberships: u32,
}

impl super::Orchestrator {
    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
        shuttle.s3.bucket,
        shuttle.s3.key,
    ))]
    pub async fn fetch_s3_json<T: DeserializeOwned>(
        &self,
        metric: &str,
        user_id: &UserId,
    ) -> Result<T, AnalyticsError> {
        let bucket = &self.config.s3_materialized_analytics;
        Span::current().record("shuttle.s3.bucket", bucket);

        let key = format!(
            "usage_save_json/{}/{}/{}/output.json",
            self.config.shuttle_env.to_terraform_str(),
            metric,
            user_id
        );

        Span::current().record("shuttle.s3.key", key.as_str());

        let object = match self.s3.get_object().bucket(bucket).key(&key).send().await {
            Ok(object) => object,
            Err(err) => {
                if err
                    .as_service_error()
                    .is_some_and(|err| err.is_no_such_key())
                {
                    return Err(AnalyticsError::NotFound(user_id.to_string()));
                } else {
                    return Err(Box::new(err).into());
                }
            }
        };

        let bytes_all = object.body.collect().await?.into_bytes();
        let bytes_ref = bytes_all.as_ref();

        let res = serde_json::from_slice::<T>(bytes_ref)?;

        Ok(res)
    }
}

#[instrument(skip_all)]
pub fn build_user_usage_response(
    metrics: &HashMap<ProjectId, UserProjectCombined>,
    user_overview_data: Option<UserOverview>,
    user: &User,
) -> Result<UserUsageResponse, ApiError> {
    // The billing cycle fields are set in every project metric we receive, but the billing cycle
    // is the same across a user's projects, so we just extract it from the first value, if there
    // are any values.
    let billing_cycle = metrics
        .values()
        .next()
        .map(|usage| UserBillingCycle {
            start: usage.aggregate.billing_cycle_start_date,
            end: usage.aggregate.billing_cycle_end_date,
        })
        // If we can't retrieve the billing cycle from projects, try to get it from user data.
        .or(user_overview_data.as_ref().map(|data| UserBillingCycle {
            start: data.proj_overview.billing_cycle_start_date,
            end: data.proj_overview.billing_cycle_end_date,
        }));

    // Convert user overview data directly
    let user_overview_response = user_overview_data
        .map(|data| {
            Result::<_, ApiError>::Ok(UserOverviewResponse {
                custom_domains: UserUsageCustomDomains {
                    used: data.proj_overview.custom_domain_count,
                    limit: user.custom_domain_limit().0,
                },
                projects: UserUsageProjects {
                    used: data.proj_overview.project_count,
                    limit: user.project_slots_limit()?,
                },
                team_members: Some(UserUsageTeamMembers {
                    used: data.proj_overview.team_memberships,
                    limit: user.team_members_limit(),
                }),
            })
        })
        .transpose()?;

    let mut projects = HashMap::with_capacity(metrics.len());

    for (project_id, project_metric) in metrics.iter() {
        // Convert daily data from UserProjectCombinedDaily to ProjectUsageDaily
        let daily_data: Vec<ProjectUsageDaily> = project_metric
            .daily
            .iter()
            .map(|daily| ProjectUsageDaily {
                avg_cpu_utilised: daily.avg_cpu_utilised,
                avg_mem_utilised: daily.avg_mem_utilised,
                billable_vcpu_hours: daily.billable_vcpu_hours,
                build_minutes: daily.build_minutes,
                isodate: daily.isodate,
                max_cpu_reserved: daily.max_cpu_reserved,
                max_mem_reserved: daily.max_mem_reserved,
                min_cpu_reserved: daily.min_cpu_reserved,
                min_mem_reserved: daily.min_mem_reserved,
                reserved_vcpu_hours: daily.reserved_vcpu_hours,
                runtime_minutes: daily.runtime_minutes,
            })
            .collect();

        let response = ProjectUsageResponse {
            build_minutes: ProjectUsageBuild {
                used: project_metric.aggregate.total_build_minutes,
                limit: user.build_minutes_limit(),
            },
            vcpu: ProjectUsageVCPU {
                reserved_hours: project_metric.aggregate.total_reserved_vcpu_hours,
                billable_hours: project_metric.aggregate.total_billable_vcpu_hours,
            },
            daily: daily_data,
        };

        projects.insert(project_id.to_string(), response);
    }

    Ok(UserUsageResponse {
        billing_cycle,
        user: user_overview_response,
        projects,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::NaiveDate;
    use chrono::Utc;
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use shuttle_backends_internal::key::ApiKey;
    use shuttle_common::models::{
        project::{ProjectUsageBuild, ProjectUsageDaily, ProjectUsageResponse, ProjectUsageVCPU},
        user::{
            AccountTier, UserBillingCycle, UserOverviewResponse, UserUsageCustomDomains,
            UserUsageProjects, UserUsageResponse, UserUsageTeamMembers,
        },
    };
    use shuttle_common::secrets::Secret;
    use std::str::FromStr;

    use crate::state::{types::UserId, users::User};
    use crate::{
        orchestrator::analytics::{
            build_user_usage_response, UserOverview, UserOverviewData, UserProjectCombined,
            UserProjectCombinedAggregate, UserProjectCombinedDaily,
        },
        state::types::ProjectId,
    };

    #[rstest]
    #[case::single_project_with_team(
        HashMap::from([
            (
                ProjectId::from_str("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF").unwrap(),
                UserProjectCombined {
                    aggregate: UserProjectCombinedAggregate {
                        billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                        billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                        total_build_minutes: 10,
                        total_reserved_vcpu_hours: 2.0,
                        total_billable_vcpu_hours: 1.0,
                    },
                    daily: vec![
                        UserProjectCombinedDaily {
                            avg_cpu_utilised: 6.93,
                            avg_mem_utilised: 1.0,
                            billable_vcpu_hours: 0.0,
                            billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                            billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                            build_minutes: 0,
                            isodate: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                            max_cpu_reserved: 256.0,
                            max_mem_reserved: 512.0,
                            min_cpu_reserved: 256.0,
                            min_mem_reserved: 512.0,
                            network_egress_bytes: 524400.0,
                            network_ingress_bytes: 787620.0,
                            reserved_vcpu_hours: 6.0,
                            runtime_minutes: 1440,
                        },
                        UserProjectCombinedDaily {
                            avg_cpu_utilised: 6.92,
                            avg_mem_utilised: 1.0,
                            billable_vcpu_hours: 0.0,
                            billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                            billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                            build_minutes: 0,
                            isodate: NaiveDate::from_ymd_opt(2025, 5, 2).unwrap(),
                            max_cpu_reserved: 256.0,
                            max_mem_reserved: 512.0,
                            min_cpu_reserved: 256.0,
                            min_mem_reserved: 512.0,
                            network_egress_bytes: 525960.0,
                            network_ingress_bytes: 788640.0,
                            reserved_vcpu_hours: 6.0,
                            runtime_minutes: 1440,
                        }
                    ],
                }
            )
        ]),
        Some(UserOverview {
            proj_overview: UserOverviewData {
                billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                custom_domain_count: 3,
                project_count: 5,
                team_memberships: 2,
            }
        }),
        UserUsageResponse {
            billing_cycle: Some(UserBillingCycle {
                start: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                end: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
            }),
            user: Some(UserOverviewResponse {
                custom_domains: UserUsageCustomDomains {
                    used: 3,
                    limit: 1, // FREE_TIER_DOMAINS_LIMIT from constants
                },
                projects: UserUsageProjects {
                    used: 5,
                    limit: 3, // FREE_TIER_PROJECT_SLOTS from constants
                },
                team_members: Some(UserUsageTeamMembers {
                    used: 2,
                    limit: 0, // Basic tier: no team members allowed
                }),
            }),
            projects: HashMap::from([
                (
                    "proj_01JV9MTDXFBQ1QWXMYH4JP0QWF".to_string(),
                    ProjectUsageResponse {
                        build_minutes: ProjectUsageBuild {
                            used: 10,
                            limit: 100,
                        },
                        vcpu: ProjectUsageVCPU {
                            reserved_hours: 2.0,
                            billable_hours: 1.0,
                        },
                        daily: vec![
                            ProjectUsageDaily {
                                avg_cpu_utilised: 6.93,
                                avg_mem_utilised: 1.0,
                                billable_vcpu_hours: 0.0,
                                build_minutes: 0,
                                isodate: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                                max_cpu_reserved: 256.0,
                                max_mem_reserved: 512.0,
                                min_cpu_reserved: 256.0,
                                min_mem_reserved: 512.0,
                                reserved_vcpu_hours: 6.0,
                                runtime_minutes: 1440,
                            },
                            ProjectUsageDaily {
                                avg_cpu_utilised: 6.92,
                                avg_mem_utilised: 1.0,
                                billable_vcpu_hours: 0.0,
                                build_minutes: 0,
                                isodate: NaiveDate::from_ymd_opt(2025, 5, 2).unwrap(),
                                max_cpu_reserved: 256.0,
                                max_mem_reserved: 512.0,
                                min_cpu_reserved: 256.0,
                                min_mem_reserved: 512.0,
                                reserved_vcpu_hours: 6.0,
                                runtime_minutes: 1440,
                            }
                        ],
                    }
                )
            ])
        }
    )]
    #[case::single_project_no_team(
        HashMap::from([
            (
                ProjectId::from_str("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF").unwrap(),
                UserProjectCombined {
                    aggregate: UserProjectCombinedAggregate {
                        billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                        billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                        total_build_minutes: 5,
                        total_reserved_vcpu_hours: 1.0,
                        total_billable_vcpu_hours: 0.5,
                    },
                    daily: vec![],
                }
            )
        ]),
        Some(UserOverview {
            proj_overview: UserOverviewData {
                billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                custom_domain_count: 1,
                project_count: 2,
                team_memberships: 0,
            }
        }),
        UserUsageResponse {
            billing_cycle: Some(UserBillingCycle {
                start: NaiveDate::from_ymd_opt(2025, 5, 1).unwrap(),
                end: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
            }),
            user: Some(UserOverviewResponse {
                custom_domains: UserUsageCustomDomains {
                    used: 1,
                    limit: 1,
                },
                projects: UserUsageProjects {
                    used: 2,
                    limit: 3,
                },
                team_members: Some(UserUsageTeamMembers { used: 0, limit: 0 }),
            }),
            projects: HashMap::from([
                (
                    "proj_01JV9MTDXFBQ1QWXMYH4JP0QWF".to_string(),
                    ProjectUsageResponse {
                        build_minutes: ProjectUsageBuild {
                            used: 5,
                            limit: 100,
                        },
                        vcpu: ProjectUsageVCPU {
                            reserved_hours: 1.0,
                            billable_hours: 0.5,
                        },
                        daily: vec![],
                    }
                )
            ])
        }
    )]
    fn test_build_user_usage_response(
        #[case] metrics: HashMap<ProjectId, UserProjectCombined>,
        #[case] user_overview: Option<UserOverview>,
        #[case] expected: UserUsageResponse,
    ) {
        let user = User {
            id: UserId::from_str("user_123").unwrap(),
            auth0_id: Some("auth0|xyz".into()),
            account_tier: AccountTier::Basic,
            created_at: Utc::now(),
            key: Secret::new(ApiKey::generate()),
            subscriptions: Some(Vec::new()),
            flags: Some(Vec::new()),
            suspended_at: None,
        };

        let result = build_user_usage_response(&metrics, user_overview, &user).unwrap();

        // Test billing cycle
        assert_eq!(
            result.billing_cycle.as_ref().unwrap(),
            expected.billing_cycle.as_ref().unwrap()
        );

        // Test user overview data
        assert_eq!(result.user, expected.user);

        // Test project data
        let result_proj = result
            .projects
            .get("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF")
            .unwrap();
        let expected_proj = expected
            .projects
            .get("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF")
            .unwrap();

        assert_eq!(result_proj, expected_proj);
    }
}
