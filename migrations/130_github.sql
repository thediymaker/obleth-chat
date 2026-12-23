-- GitHub, connected once. An administrator makes a GitHub App for this installation
-- (one click, under Settings › Connections); each person then connects their own GitHub
-- account to it, and a project is linked to a repository it pushes to and pulls
-- from. Nobody pastes a token for each push any more.

-- The installation's GitHub App. The client secret is sealed with the installation's
-- secret key. Chat keeps no private key of the app: it only ever acts as the person
-- who connected.
CREATE TABLE github_app (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    app_id BIGINT,
    slug TEXT NOT NULL CHECK (slug ~ '^[A-Za-z0-9][A-Za-z0-9-]{0,99}$'),
    name TEXT NOT NULL CHECK (CHAR_LENGTH(name) BETWEEN 1 AND 100),
    client_id TEXT NOT NULL CHECK (client_id ~ '^[A-Za-z0-9._-]{1,100}$'),
    client_secret BYTEA NOT NULL CHECK (OCTET_LENGTH(client_secret) BETWEEN 1 AND 2048),
    owner_login TEXT CHECK (CHAR_LENGTH(owner_login) <= 100),
    -- Whether the app asked for the permission that lets it create repositories.
    creates_repositories BOOLEAN NOT NULL DEFAULT FALSE,
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- A person on their way to GitHub and back: the state they carry, hashed, bound to
-- the sign-in that started it. 'app' is an administrator making the GitHub App,
-- 'connect' a person connecting their account. Used once; lasts ten minutes.
CREATE TABLE github_trips (
    state_hash BYTEA PRIMARY KEY CHECK (OCTET_LENGTH(state_hash) = 32),
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id UUID NOT NULL REFERENCES auth_sessions(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK (purpose IN ('app', 'connect')),
    pkce_verifier TEXT CHECK (CHAR_LENGTH(pkce_verifier) BETWEEN 43 AND 128),
    options JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (OCTET_LENGTH(options::text) <= 1024),
    return_to TEXT CHECK (CHAR_LENGTH(return_to) <= 512),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX github_trips_expires_at_idx ON github_trips (expires_at);
CREATE INDEX github_trips_owner_id_idx ON github_trips (owner_id);

-- A person's GitHub account. 'app' is a sign-in through the installation's GitHub
-- App, whose tokens Chat renews; 'token' is a personal access token the person saved.
-- tokens is sealed JSON, bound to the person; it is empty once the app it came from
-- is gone, until the person connects again.
CREATE TABLE github_accounts (
    owner_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('app', 'token')),
    github_id BIGINT NOT NULL,
    login TEXT NOT NULL CHECK (CHAR_LENGTH(login) BETWEEN 1 AND 100),
    name TEXT CHECK (CHAR_LENGTH(name) <= 200),
    tokens BYTEA NOT NULL CHECK (OCTET_LENGTH(tokens) <= 8192),
    status TEXT NOT NULL DEFAULT 'connected' CHECK (status IN ('connected', 'reconnect')),
    connected_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- The repository a project's code is linked to. remote_tip is the branch on GitHub as
-- Chat last saw it; ahead and behind count the commits to push and to pull at that
-- moment, when the project's main was checked_main.
CREATE TABLE project_code_links (
    project_id UUID PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL,
    owner TEXT NOT NULL CHECK (owner ~ '^[A-Za-z0-9._-]{1,100}$'),
    name TEXT NOT NULL CHECK (name ~ '^[A-Za-z0-9._-]{1,100}$'),
    branch TEXT NOT NULL CHECK (CHAR_LENGTH(branch) BETWEEN 1 AND 200),
    url TEXT NOT NULL CHECK (CHAR_LENGTH(url) BETWEEN 1 AND 500),
    private BOOLEAN NOT NULL DEFAULT TRUE,
    auto_push BOOLEAN NOT NULL DEFAULT FALSE,
    remote_tip TEXT CHECK (remote_tip ~ '^[0-9a-f]{40}$'),
    checked_main TEXT CHECK (checked_main ~ '^[0-9a-f]{40}$'),
    ahead INTEGER NOT NULL DEFAULT 0,
    behind INTEGER NOT NULL DEFAULT 0,
    checked_at TIMESTAMPTZ,
    pushed_at TIMESTAMPTZ,
    pushed_by UUID REFERENCES users(id) ON DELETE SET NULL,
    pulled_at TIMESTAMPTZ,
    -- Why the last push after a Sync did not go through, until one does.
    push_error TEXT CHECK (CHAR_LENGTH(push_error) <= 300),
    linked_by UUID REFERENCES users(id) ON DELETE SET NULL,
    linked_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
