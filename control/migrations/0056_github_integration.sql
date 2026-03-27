CREATE TABLE gh_connections (
    token_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(user_id),
    from_url TEXT,
    installation_id BIGINT, -- does not reference gh_installations.id since an entry in that table might not exist when this is inserted
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE gh_installations (
    id BIGINT PRIMARY KEY,
    gh_account_id BIGINT NOT NULL,
    gh_account_name TEXT NOT NULL,
    gh_account_type TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE gh_installation_repos (
    installation_id BIGINT NOT NULL REFERENCES gh_installations(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (installation_id, repo_id)
);

CREATE TABLE gh_repo_links (
    installation_id BIGINT NOT NULL,
    repo_id BIGINT NOT NULL,
    project_id TEXT NOT NULL UNIQUE REFERENCES projects(id),
    branch TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (installation_id, repo_id),
    FOREIGN KEY (installation_id, repo_id) REFERENCES gh_installation_repos(installation_id, repo_id) ON DELETE CASCADE
);

ALTER TABLE deployments ADD COLUMN redeployment_of TEXT REFERENCES deployments(id);
ALTER TABLE deployments ADD COLUMN description TEXT;
ALTER TABLE deployments ADD COLUMN created_via TEXT;
