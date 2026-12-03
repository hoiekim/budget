-- budget's schema as the last server on Postgres made it (pg_dump --schema-only
-- of a database it started on), for the test of scripts/migrate-from-postgres.ts.
-- Delete with the script, once every deployment has moved to hoie-database.


-- The function below reads a table made after it, as pg_dump orders them.
SET check_function_bodies = false;

CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;

COMMENT ON EXTENSION pg_trgm IS 'text similarity measurement and index searching based on trigrams';

CREATE FUNCTION public.sharing_user_ids(viewer uuid) RETURNS uuid[]
    LANGUAGE sql STABLE PARALLEL SAFE
    AS $$
    SELECT array_append(
      ARRAY(
        SELECT peer.user_id FROM sharing_members peer
        WHERE peer.user_id <> viewer
          AND peer.group_id = (
            SELECT own.group_id FROM sharing_members own WHERE own.user_id = viewer
          )
      ),
      viewer
    )
  $$;

CREATE TABLE public.accounts (
    account_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    item_id character varying(255) NOT NULL,
    institution_id character varying(255) NOT NULL,
    name character varying(255),
    type character varying(50),
    subtype character varying(100),
    balances_available numeric(15,2),
    balances_current numeric(15,2),
    balances_limit numeric(15,2),
    balances_iso_currency_code character varying(10),
    custom_name text,
    hide boolean DEFAULT false,
    archived boolean DEFAULT false,
    label_budget_id uuid,
    graph_options_use_snapshots boolean DEFAULT true,
    graph_options_use_holding_snapshots boolean DEFAULT true,
    graph_options_use_transactions boolean DEFAULT true,
    benchmark character varying(10),
    plan_fund_mappings jsonb,
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.api_keys (
    key_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid NOT NULL,
    name character varying(255) NOT NULL,
    key_hash character varying(64) NOT NULL,
    key_prefix character varying(16) NOT NULL,
    scopes text[] DEFAULT '{}'::text[] NOT NULL,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    last_used_at timestamp with time zone,
    revoked_at timestamp with time zone,
    expires_at timestamp with time zone,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.budgets (
    budget_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid NOT NULL,
    name character varying(255) DEFAULT 'Unnamed'::character varying,
    iso_currency_code character varying(10) DEFAULT 'USD'::character varying,
    roll_over boolean DEFAULT false,
    roll_over_start_date date,
    capacities jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.categories (
    category_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid NOT NULL,
    section_id uuid NOT NULL,
    name character varying(255) DEFAULT 'Unnamed'::character varying,
    roll_over boolean DEFAULT false,
    roll_over_start_date date,
    capacities jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.charts (
    chart_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid,
    name character varying(255) DEFAULT 'Unnamed'::character varying,
    type character varying(50),
    configuration jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.cpi_snapshots (
    cpi_snapshot_id character varying(255) NOT NULL,
    series_id character varying(50) NOT NULL,
    snapshot_date date NOT NULL,
    index_value numeric(15,6) NOT NULL,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.holdings (
    holding_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    account_id character varying(255) NOT NULL,
    security_id character varying(255) NOT NULL,
    institution_price numeric(15,6),
    institution_price_as_of date,
    institution_value numeric(15,2),
    cost_basis numeric(15,2),
    quantity numeric(15,6),
    iso_currency_code character varying(10),
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.institutions (
    institution_id character varying(255) NOT NULL,
    name character varying(255),
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.investment_transactions (
    investment_transaction_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    account_id character varying(255) NOT NULL,
    security_id character varying(255),
    date date NOT NULL,
    name text,
    amount numeric(15,2),
    quantity numeric(15,6),
    price numeric(15,6),
    iso_currency_code character varying(10),
    type text,
    subtype text,
    label_budget_id uuid,
    label_category_id uuid,
    label_memo text,
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false,
    source character varying(20) DEFAULT 'plaid'::character varying NOT NULL
);

CREATE TABLE public.items (
    item_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    access_token character varying(255),
    institution_id character varying(255),
    available_products text[],
    cursor text,
    status character varying(50),
    status_reason character varying(50),
    provider character varying(50),
    last_sync_status character varying(20),
    last_sync_at timestamp with time zone,
    last_sync_error text,
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.recurrings (
    recurring_id uuid NOT NULL,
    user_id uuid NOT NULL,
    merchant_key text NOT NULL,
    merchant_name text NOT NULL,
    cadence character varying(20) NOT NULL,
    is_income boolean NOT NULL,
    status character varying(20) NOT NULL,
    transaction_ids text[] DEFAULT '{}'::text[] NOT NULL,
    label_budget_id uuid,
    label_category_id uuid,
    splits jsonb DEFAULT '[]'::jsonb NOT NULL,
    splits_since date,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.rejected_categories (
    transaction_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    category_id uuid NOT NULL,
    rejected_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.sections (
    section_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid NOT NULL,
    budget_id uuid NOT NULL,
    name character varying(255) DEFAULT 'Unnamed'::character varying,
    roll_over boolean DEFAULT false,
    roll_over_start_date date,
    capacities jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.securities (
    security_id character varying(255) NOT NULL,
    name character varying(255),
    ticker_symbol character varying(50),
    type character varying(50),
    close_price numeric(15,6),
    close_price_as_of date,
    iso_currency_code character varying(10),
    isin character varying(50),
    cusip character varying(50),
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.sessions (
    session_id character varying(255) NOT NULL,
    user_user_id uuid,
    user_username character varying(255),
    cookie_original_max_age bigint,
    cookie_max_age bigint,
    cookie_signed boolean,
    cookie_expires timestamp with time zone,
    cookie_http_only boolean,
    cookie_path text,
    cookie_domain text,
    cookie_secure boolean,
    cookie_same_site character varying(50),
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    auth_sid text,
    auth_refresh_token text,
    auth_recheck_at timestamp with time zone
);

CREATE TABLE public.sharing_email_invitations (
    invitation_id uuid DEFAULT gen_random_uuid() NOT NULL,
    inviter_user_id uuid NOT NULL,
    invitee_email character varying(255) NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.sharing_invitations (
    invitation_id uuid DEFAULT gen_random_uuid() NOT NULL,
    inviter_user_id uuid NOT NULL,
    invitee_user_id uuid NOT NULL,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.sharing_members (
    user_id uuid NOT NULL,
    group_id uuid NOT NULL,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE public.snapshots (
    snapshot_id character varying(255) NOT NULL,
    user_id uuid,
    snapshot_date timestamp with time zone NOT NULL,
    snapshot_type character varying(50) NOT NULL,
    account_id character varying(255),
    balances_available numeric(15,2),
    balances_current numeric(15,2),
    balances_limit numeric(15,2),
    balances_iso_currency_code character varying(10),
    security_id character varying(255),
    close_price numeric(15,6),
    holding_account_id character varying(255),
    holding_security_id character varying(255),
    institution_price numeric(15,6),
    institution_value numeric(15,2),
    cost_basis numeric(15,2),
    quantity numeric(15,6),
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.split_transactions (
    split_transaction_id uuid DEFAULT gen_random_uuid() NOT NULL,
    user_id uuid NOT NULL,
    transaction_id character varying(255) NOT NULL,
    account_id character varying(255) NOT NULL,
    amount numeric(15,2) DEFAULT 0,
    date date NOT NULL,
    custom_name text DEFAULT ''::text,
    label_budget_id uuid,
    label_category_id uuid,
    label_memo text,
    label_category_confidence double precision,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.transaction_pairs (
    pair_id uuid NOT NULL,
    user_id uuid NOT NULL,
    transaction_id_a character varying(255) NOT NULL,
    transaction_id_b character varying(255) NOT NULL,
    status character varying(20) NOT NULL,
    created_at timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

CREATE TABLE public.transactions (
    transaction_id character varying(255) NOT NULL,
    user_id uuid NOT NULL,
    account_id character varying(255) NOT NULL,
    name text,
    merchant_name text,
    amount numeric(15,2),
    iso_currency_code character varying(10),
    date date NOT NULL,
    pending boolean DEFAULT false,
    pending_transaction_id character varying(255),
    payment_channel text,
    location_country text,
    location_region text,
    location_city text,
    label_budget_id uuid,
    label_category_id uuid,
    label_memo text,
    label_category_confidence double precision,
    raw jsonb,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false,
    source character varying(20) DEFAULT 'plaid'::character varying NOT NULL
);

CREATE TABLE public.users (
    user_id uuid DEFAULT gen_random_uuid() NOT NULL,
    username character varying(255) NOT NULL,
    password character varying(255),
    email character varying(255),
    expiry timestamp with time zone,
    token character varying(255),
    auth_sub text,
    updated timestamp with time zone DEFAULT CURRENT_TIMESTAMP,
    is_deleted boolean DEFAULT false
);

ALTER TABLE ONLY public.accounts
    ADD CONSTRAINT accounts_pkey PRIMARY KEY (account_id);

ALTER TABLE ONLY public.api_keys
    ADD CONSTRAINT api_keys_key_hash_key UNIQUE (key_hash);

ALTER TABLE ONLY public.api_keys
    ADD CONSTRAINT api_keys_pkey PRIMARY KEY (key_id);

ALTER TABLE ONLY public.budgets
    ADD CONSTRAINT budgets_pkey PRIMARY KEY (budget_id);

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_pkey PRIMARY KEY (category_id);

ALTER TABLE ONLY public.charts
    ADD CONSTRAINT charts_pkey PRIMARY KEY (chart_id);

ALTER TABLE ONLY public.cpi_snapshots
    ADD CONSTRAINT cpi_snapshots_pkey PRIMARY KEY (cpi_snapshot_id);

ALTER TABLE ONLY public.holdings
    ADD CONSTRAINT holdings_pkey PRIMARY KEY (holding_id);

ALTER TABLE ONLY public.institutions
    ADD CONSTRAINT institutions_pkey PRIMARY KEY (institution_id);

ALTER TABLE ONLY public.investment_transactions
    ADD CONSTRAINT investment_transactions_pkey PRIMARY KEY (investment_transaction_id);

ALTER TABLE ONLY public.items
    ADD CONSTRAINT items_pkey PRIMARY KEY (item_id);

ALTER TABLE ONLY public.recurrings
    ADD CONSTRAINT recurrings_pkey PRIMARY KEY (recurring_id);

ALTER TABLE ONLY public.recurrings
    ADD CONSTRAINT recurrings_user_merchant_direction_unique UNIQUE (user_id, merchant_key, is_income);

ALTER TABLE ONLY public.rejected_categories
    ADD CONSTRAINT rejected_categories_pkey PRIMARY KEY (transaction_id, category_id);

ALTER TABLE ONLY public.sections
    ADD CONSTRAINT sections_pkey PRIMARY KEY (section_id);

ALTER TABLE ONLY public.securities
    ADD CONSTRAINT securities_pkey PRIMARY KEY (security_id);

ALTER TABLE ONLY public.sessions
    ADD CONSTRAINT sessions_pkey PRIMARY KEY (session_id);

ALTER TABLE ONLY public.sharing_email_invitations
    ADD CONSTRAINT sharing_email_invitations_pair_unique UNIQUE (inviter_user_id, invitee_email);

ALTER TABLE ONLY public.sharing_email_invitations
    ADD CONSTRAINT sharing_email_invitations_pkey PRIMARY KEY (invitation_id);

ALTER TABLE ONLY public.sharing_invitations
    ADD CONSTRAINT sharing_invitations_pair_unique UNIQUE (inviter_user_id, invitee_user_id);

ALTER TABLE ONLY public.sharing_invitations
    ADD CONSTRAINT sharing_invitations_pkey PRIMARY KEY (invitation_id);

ALTER TABLE ONLY public.sharing_members
    ADD CONSTRAINT sharing_members_pkey PRIMARY KEY (user_id);

ALTER TABLE ONLY public.snapshots
    ADD CONSTRAINT snapshots_pkey PRIMARY KEY (snapshot_id);

ALTER TABLE ONLY public.split_transactions
    ADD CONSTRAINT split_transactions_pkey PRIMARY KEY (split_transaction_id);

ALTER TABLE ONLY public.transaction_pairs
    ADD CONSTRAINT transaction_pairs_pair_unique UNIQUE (transaction_id_a, transaction_id_b);

ALTER TABLE ONLY public.transaction_pairs
    ADD CONSTRAINT transaction_pairs_pkey PRIMARY KEY (pair_id);

ALTER TABLE ONLY public.transactions
    ADD CONSTRAINT transactions_pkey PRIMARY KEY (transaction_id);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_auth_sub_key UNIQUE (auth_sub);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_pkey PRIMARY KEY (user_id);

ALTER TABLE ONLY public.users
    ADD CONSTRAINT users_username_key UNIQUE (username);

CREATE INDEX idx_accounts_institution_id ON public.accounts USING btree (institution_id);

CREATE INDEX idx_accounts_item_id ON public.accounts USING btree (item_id);

CREATE INDEX idx_accounts_user_id ON public.accounts USING btree (user_id);

CREATE INDEX idx_api_keys_key_hash ON public.api_keys USING btree (key_hash);

CREATE INDEX idx_api_keys_user_id ON public.api_keys USING btree (user_id);

CREATE INDEX idx_budgets_user_id ON public.budgets USING btree (user_id);

CREATE INDEX idx_categories_section_id ON public.categories USING btree (section_id);

CREATE INDEX idx_categories_user_id ON public.categories USING btree (user_id);

CREATE INDEX idx_charts_user_id ON public.charts USING btree (user_id);

CREATE INDEX idx_cpi_snapshots_series_id ON public.cpi_snapshots USING btree (series_id);

CREATE INDEX idx_holdings_account_id ON public.holdings USING btree (account_id);

CREATE INDEX idx_holdings_security_id ON public.holdings USING btree (security_id);

CREATE INDEX idx_holdings_user_id ON public.holdings USING btree (user_id);

CREATE INDEX idx_investment_transactions_account_id ON public.investment_transactions USING btree (account_id);

CREATE INDEX idx_investment_transactions_date ON public.investment_transactions USING btree (date);

CREATE INDEX idx_investment_transactions_user_id_investment_transaction_id ON public.investment_transactions USING btree (user_id, investment_transaction_id);

CREATE INDEX idx_investment_transactions_user_id_updated ON public.investment_transactions USING btree (user_id, updated);

CREATE INDEX idx_items_institution_id ON public.items USING btree (institution_id);

CREATE INDEX idx_items_user_id ON public.items USING btree (user_id);

CREATE INDEX idx_recurrings_user_id_merchant_key ON public.recurrings USING btree (user_id, merchant_key);

CREATE INDEX idx_recurrings_user_id_updated ON public.recurrings USING btree (user_id, updated);

CREATE INDEX idx_rejected_categories_user_id ON public.rejected_categories USING btree (user_id);

CREATE INDEX idx_sections_budget_id ON public.sections USING btree (budget_id);

CREATE INDEX idx_sections_user_id ON public.sections USING btree (user_id);

CREATE INDEX idx_sessions_auth_sid ON public.sessions USING btree (auth_sid);

CREATE INDEX idx_sessions_user_user_id ON public.sessions USING btree (user_user_id);

CREATE INDEX idx_sharing_email_invitations_invitee_email ON public.sharing_email_invitations USING btree (invitee_email);

CREATE INDEX idx_sharing_invitations_invitee_user_id ON public.sharing_invitations USING btree (invitee_user_id);

CREATE INDEX idx_sharing_members_group_id ON public.sharing_members USING btree (group_id);

CREATE INDEX idx_snapshots_account_id ON public.snapshots USING btree (account_id);

CREATE INDEX idx_snapshots_holding_account_id ON public.snapshots USING btree (holding_account_id);

CREATE INDEX idx_snapshots_security_id ON public.snapshots USING btree (security_id);

CREATE INDEX idx_snapshots_snapshot_date ON public.snapshots USING btree (snapshot_date);

CREATE INDEX idx_snapshots_snapshot_type ON public.snapshots USING btree (snapshot_type);

CREATE INDEX idx_snapshots_user_id_snapshot_id ON public.snapshots USING btree (user_id, snapshot_id);

CREATE INDEX idx_snapshots_user_id_updated ON public.snapshots USING btree (user_id, updated);

CREATE INDEX idx_split_transactions_account_id ON public.split_transactions USING btree (account_id);

CREATE INDEX idx_split_transactions_transaction_id ON public.split_transactions USING btree (transaction_id);

CREATE INDEX idx_split_transactions_user_id_updated ON public.split_transactions USING btree (user_id, updated);

CREATE INDEX idx_transaction_pairs_transaction_id_a ON public.transaction_pairs USING btree (transaction_id_a);

CREATE INDEX idx_transaction_pairs_transaction_id_b ON public.transaction_pairs USING btree (transaction_id_b);

CREATE INDEX idx_transaction_pairs_user_id_updated ON public.transaction_pairs USING btree (user_id, updated);

CREATE INDEX idx_transactions_account_id ON public.transactions USING btree (account_id);

CREATE INDEX idx_transactions_date ON public.transactions USING btree (date);

CREATE INDEX idx_transactions_pending ON public.transactions USING btree (pending);

CREATE INDEX idx_transactions_user_id_transaction_id ON public.transactions USING btree (user_id, transaction_id);

CREATE INDEX idx_transactions_user_id_updated ON public.transactions USING btree (user_id, updated);

CREATE UNIQUE INDEX idx_users_lower_email ON public.users USING btree (lower((email)::text)) WHERE (email IS NOT NULL);

ALTER TABLE ONLY public.accounts
    ADD CONSTRAINT accounts_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.api_keys
    ADD CONSTRAINT api_keys_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.budgets
    ADD CONSTRAINT budgets_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_section_id_fkey FOREIGN KEY (section_id) REFERENCES public.sections(section_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.categories
    ADD CONSTRAINT categories_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.charts
    ADD CONSTRAINT charts_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.holdings
    ADD CONSTRAINT holdings_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.investment_transactions
    ADD CONSTRAINT investment_transactions_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.items
    ADD CONSTRAINT items_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.recurrings
    ADD CONSTRAINT recurrings_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.rejected_categories
    ADD CONSTRAINT rejected_categories_category_id_fkey FOREIGN KEY (category_id) REFERENCES public.categories(category_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.rejected_categories
    ADD CONSTRAINT rejected_categories_transaction_id_fkey FOREIGN KEY (transaction_id) REFERENCES public.transactions(transaction_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.rejected_categories
    ADD CONSTRAINT rejected_categories_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.sections
    ADD CONSTRAINT sections_budget_id_fkey FOREIGN KEY (budget_id) REFERENCES public.budgets(budget_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.sections
    ADD CONSTRAINT sections_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.sharing_email_invitations
    ADD CONSTRAINT sharing_email_invitations_inviter_user_id_fkey FOREIGN KEY (inviter_user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.sharing_invitations
    ADD CONSTRAINT sharing_invitations_invitee_user_id_fkey FOREIGN KEY (invitee_user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.sharing_invitations
    ADD CONSTRAINT sharing_invitations_inviter_user_id_fkey FOREIGN KEY (inviter_user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.sharing_members
    ADD CONSTRAINT sharing_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.split_transactions
    ADD CONSTRAINT split_transactions_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.transaction_pairs
    ADD CONSTRAINT transaction_pairs_transaction_id_a_fkey FOREIGN KEY (transaction_id_a) REFERENCES public.transactions(transaction_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.transaction_pairs
    ADD CONSTRAINT transaction_pairs_transaction_id_b_fkey FOREIGN KEY (transaction_id_b) REFERENCES public.transactions(transaction_id) ON DELETE CASCADE;

ALTER TABLE ONLY public.transaction_pairs
    ADD CONSTRAINT transaction_pairs_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

ALTER TABLE ONLY public.transactions
    ADD CONSTRAINT transactions_user_id_fkey FOREIGN KEY (user_id) REFERENCES public.users(user_id) ON DELETE RESTRICT;

