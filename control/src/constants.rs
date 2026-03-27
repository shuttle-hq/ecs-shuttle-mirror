pub const PROJECT_NONCE_LENGTH: usize = 4;
pub const PROJECT_SECRET_LENGTH: usize = 32;

pub const TOTAL_CONCURRENT_BUILD_LIMIT: i32 = 200;
pub const PROJECT_CONCURRENT_BUILD_LIMIT: i32 = 2;
pub const FREE_TIER_BUILD_MINUTES_LIMIT: u32 = 100;
pub const GROWTH_TIER_BUILD_MINUTES_LIMIT: u32 = 250;
pub const EMPLOYEE_TIER_BUILD_MINUTES_LIMIT: u32 = 2000;

pub const FREE_TIER_ACTIVE_PROJECTS: u32 = 0;
pub const FREE_TIER_PROJECT_SLOTS: u32 = 3;
pub const PRO_TRIAL_TIER_PROJECT_SLOTS: u32 = 3;
pub const PRO_TIER_INCLUDED_PROJECT_SLOTS: u32 = 3;
pub const PRO_TIER_INCLUDED_ACTIVE_PROJECTS: u32 = 3;
pub const PRO_TIER_PROJECT_SLOTS: u32 = 10;
pub const GROWTH_TIER_PROJECT_SLOTS: u32 = 50;
pub const EMPLOYEE_TIER_PROJECT_SLOTS: u32 = 15;

pub const FREE_TIER_DOMAINS_LIMIT: u32 = 1;
pub const FREE_TIER_DOMAINS_LIMIT_PER_PROJ: u32 = 1;
pub const PRO_TRIAL_TIER_DOMAINS_LIMIT: u32 = 3;
pub const PRO_TRIAL_TIER_DOMAINS_LIMIT_PER_PROJ: u32 = 1;
// hard caps on pro and growth tier that can be raised if needed
pub const PRO_TIER_DOMAINS_LIMIT: u32 = 50;
pub const PRO_TIER_DOMAINS_LIMIT_PER_PROJ: u32 = 10;

pub const GROWTH_TIER_DEFAULT_TEAM_SEATS: u32 = 10;

pub const DEVICE_AUTH_TOKEN_LENGTH: usize = 16;

pub const SHUTTLINGS_PROJECT_NAME_PREFIX: &str = "shuttlings-";
pub const SHUTTLINGS_PROJECT_NAME_PREFIX_SQL: &str = "shuttlings-%";

pub const DEPLOYMENT_CREATED_VIA_GITHUB: &str = "github";

pub mod flags {
    //! Feature flags

    pub const FF_TEAMS: &str = "teams";
    pub const FF_RDS: &str = "rds";
    pub const FF_FULL_OTEL_EXPORT: &str = "full-otel-export";
    pub const FF_ALB: &str = "alb";
    pub const FF_EXTRA_PROJECTS_1: &str = "extra-projects-1";
    pub const FF_EXTRA_PROJECTS_5: &str = "extra-projects-5";
    pub const FF_EXTRA_PROJECTS_10: &str = "extra-projects-10";
}

pub mod tags {
    //! Keys for AWS resource tags.

    /// Should have a project ID in the value.
    pub const USER_PROJECT: &str = "UserProject";
    /// Should have true in the value.
    pub const USER_PROJECT_RESOURCE: &str = "UserProjectResource";
    /// Should have a user ID in the value.
    pub const OWNER: &str = "Owner";
    /// Should have a subdomain in the value.
    pub const SUBDOMAIN: &str = "Subdomain";
    /// Should have a domain in the value.
    pub const DOMAIN: &str = "Domain";
}

pub mod users {
    //! User ids of special users

    pub const SYSTEM_USER_ID_PREFIX: &str = "user_system";

    /// User id of the Console "admin" that fetches and creates users. Should be created manually for each Shuttle env.
    pub const CONSOLE_SYSTEM_USER_ID: &str = "user_systemConsole";
    /// User id of the janitor tasks. Should be created manually for each Shuttle env.
    pub const JANITOR_SYSTEM_USER_ID: &str = "user_systemJanitor";
    /// User id of the GitHub App integration. Should be created manually for each Shuttle env.
    pub const GITHUB_APP_SYSTEM_USER_ID: &str = "user_systemGitHubApp";
}
