// @generated automatically by Diesel CLI.

pub mod sql_types {
    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "activity_type"))]
    #[diesel(enum_type)]
    pub struct ActivityType;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "api_token_type"))]
    #[diesel(enum_type)]
    pub struct ApiTokenType;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "connection_type"))]
    #[diesel(enum_type)]
    pub struct ConnectionType;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "detection_status"))]
    #[diesel(enum_type)]
    pub struct DetectionStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "document_kind"))]
    #[diesel(enum_type)]
    pub struct DocumentKind;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "document_stage"))]
    #[diesel(enum_type)]
    pub struct DocumentStage;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "identity_provider"))]
    #[diesel(enum_type)]
    pub struct IdentityProvider;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "invite_status"))]
    #[diesel(enum_type)]
    pub struct InviteStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "notification_event"))]
    #[diesel(enum_type)]
    pub struct NotificationEvent;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "outbox_status"))]
    #[diesel(enum_type)]
    pub struct OutboxStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "policy_kind"))]
    #[diesel(enum_type)]
    pub struct PolicyKind;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "provider_type"))]
    #[diesel(enum_type)]
    pub struct ProviderType;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "review_event_kind"))]
    #[diesel(enum_type)]
    pub struct ReviewEventKind;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "review_status"))]
    #[diesel(enum_type)]
    pub struct ReviewStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "sync_deletion_policy"))]
    #[diesel(enum_type)]
    pub struct SyncDeletionPolicy;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "sync_mode"))]
    #[diesel(enum_type)]
    pub struct SyncMode;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "sync_status"))]
    #[diesel(enum_type)]
    pub struct SyncStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "sync_trigger_type"))]
    #[diesel(enum_type)]
    pub struct SyncTriggerType;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "webhook_event"))]
    #[diesel(enum_type)]
    pub struct WebhookEvent;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "webhook_status"))]
    #[diesel(enum_type)]
    pub struct WebhookStatus;

    #[derive(Clone, diesel::query_builder::QueryId, diesel::sql_types::SqlType)]
    #[diesel(postgres_type(name = "workspace_role"))]
    #[diesel(enum_type)]
    pub struct WorkspaceRole;
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ApiTokenType;

    account_api_tokens (id) {
        id -> Uuid,
        account_id -> Uuid,
        display_name -> Text,
        session_type -> ApiTokenType,
        ip_address -> Nullable<Inet>,
        user_agent -> Nullable<Text>,
        is_remembered -> Bool,
        issued_at -> Timestamptz,
        expired_at -> Nullable<Timestamptz>,
        last_used_at -> Nullable<Timestamptz>,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::IdentityProvider;

    account_identities (id) {
        id -> Uuid,
        account_id -> Uuid,
        provider -> IdentityProvider,
        secret -> Nullable<Text>,
        provider_subject -> Nullable<Text>,
        provider_email -> Nullable<Text>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::NotificationEvent;

    account_notifications (id) {
        id -> Uuid,
        account_id -> Uuid,
        notify_type -> NotificationEvent,
        read_at -> Nullable<Timestamptz>,
        params -> Jsonb,
        created_at -> Timestamptz,
        expires_at -> Nullable<Timestamptz>,
        workspace_id -> Uuid,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    accounts (id) {
        id -> Uuid,
        is_verified -> Bool,
        is_suspended -> Bool,
        username -> Text,
        display_name -> Nullable<Text>,
        email_address -> Text,
        avatar_url -> Nullable<Text>,
        timezone -> Text,
        locale -> Text,
        password_changed_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ActivityType;

    workspace_activities (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        activity_type -> ActivityType,
        params -> Jsonb,
        ip_address -> Nullable<Inet>,
        user_agent -> Nullable<Text>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::OutboxStatus;

    workspace_assistant_jobs (id) {
        id -> Uuid,
        comment_id -> Uuid,
        job -> Jsonb,
        status -> OutboxStatus,
        attempts -> Int4,
        next_attempt_at -> Timestamptz,
        created_at -> Timestamptz,
        resolved_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_blobs (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        content_hash -> Bytea,
        file_size_bytes -> Int8,
        storage_path -> Text,
        storage_bucket -> Text,
        audit_digest -> Nullable<Bytea>,
        ref_count -> Int4,
        created_at -> Timestamptz,
        purged_at -> Nullable<Timestamptz>,
        reclaimed_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::SyncMode;
    use super::sql_types::SyncDeletionPolicy;

    workspace_connection_schedule (connection_id) {
        connection_id -> Uuid,
        sync_mode -> SyncMode,
        schedule_cron -> Nullable<Text>,
        deletion_policy -> SyncDeletionPolicy,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::SyncTriggerType;
    use super::sql_types::SyncStatus;

    workspace_connection_syncs (id) {
        id -> Uuid,
        connection_id -> Uuid,
        account_id -> Uuid,
        trigger_type -> SyncTriggerType,
        status -> SyncStatus,
        records_synced -> Int8,
        attempt -> Int4,
        error_message -> Nullable<Text>,
        metadata -> Jsonb,
        started_at -> Timestamptz,
        completed_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ConnectionType;

    workspace_connections (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        display_name -> Text,
        provider -> Text,
        connection_type -> ConnectionType,
        encrypted_data -> Bytea,
        is_active -> Bool,
        metadata -> Jsonb,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_detection_edits (detection_id, decision_key) {
        detection_id -> Uuid,
        decision_key -> Text,
        account_id -> Uuid,
        edit -> Jsonb,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::OutboxStatus;

    workspace_detection_jobs (id) {
        id -> Uuid,
        detection_id -> Uuid,
        job -> Jsonb,
        status -> OutboxStatus,
        attempts -> Int4,
        next_attempt_at -> Timestamptz,
        created_at -> Timestamptz,
        resolved_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_detection_policy_versions (detection_id, policy_version_id) {
        detection_id -> Uuid,
        policy_version_id -> Uuid,
        position -> Int4,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::DetectionStatus;

    workspace_detections (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        input_document_id -> Uuid,
        intermediate_blob_id -> Nullable<Uuid>,
        intermediate_expires_at -> Nullable<Timestamptz>,
        report_blob_id -> Nullable<Uuid>,
        report_expires_at -> Nullable<Timestamptz>,
        status -> DetectionStatus,
        idempotency_key -> Nullable<Text>,
        retention_override -> Nullable<Jsonb>,
        metadata -> Jsonb,
        edit_set_rev -> Int4,
        base_finding_count -> Nullable<Int4>,
        finding_count -> Nullable<Int4>,
        claimed_at -> Nullable<Timestamptz>,
        started_at -> Timestamptz,
        completed_at -> Nullable<Timestamptz>,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_document_exports (document_id, connection_id) {
        document_id -> Uuid,
        connection_id -> Uuid,
        remote_key -> Text,
        exported_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_document_imports (document_id) {
        document_id -> Uuid,
        connection_id -> Uuid,
        source_key -> Text,
        imported_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::DocumentStage;

    workspace_document_states (document_id) {
        document_id -> Uuid,
        stage -> DocumentStage,
        latest_detection_id -> Nullable<Uuid>,
        has_redaction -> Bool,
        has_open_review -> Bool,
        approved_redaction_id -> Nullable<Uuid>,
        approved_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::DocumentKind;

    workspace_documents (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        blob_id -> Nullable<Uuid>,
        kind -> DocumentKind,
        display_name -> Text,
        original_filename -> Text,
        file_extension -> Text,
        metadata -> Jsonb,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
        expires_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::OutboxStatus;

    workspace_event_outbox (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        event -> Jsonb,
        ip_address -> Nullable<Inet>,
        user_agent -> Nullable<Text>,
        status -> OutboxStatus,
        attempts -> Int4,
        next_attempt_at -> Timestamptz,
        created_at -> Timestamptz,
        resolved_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::WorkspaceRole;
    use super::sql_types::InviteStatus;

    workspace_invites (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        invitee_email -> Nullable<Text>,
        invited_role -> WorkspaceRole,
        invite_token -> Text,
        invite_status -> InviteStatus,
        expires_at -> Timestamptz,
        responded_at -> Nullable<Timestamptz>,
        created_by -> Uuid,
        updated_by -> Uuid,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::WorkspaceRole;
    use super::sql_types::NotificationEvent;

    workspace_members (workspace_id, account_id) {
        workspace_id -> Uuid,
        account_id -> Uuid,
        member_role -> WorkspaceRole,
        notify_via_email -> Bool,
        notification_events_app -> Array<Nullable<NotificationEvent>>,
        notification_events_email -> Array<Nullable<NotificationEvent>>,
        created_by -> Uuid,
        updated_by -> Uuid,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::PolicyKind;

    workspace_policies (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        display_name -> Text,
        description -> Nullable<Text>,
        current_version_id -> Nullable<Uuid>,
        kind -> PolicyKind,
        content_hash -> Nullable<Bytea>,
        metadata -> Jsonb,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_policy_versions (id) {
        id -> Uuid,
        policy_id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        version_number -> Int4,
        definition -> Jsonb,
        metadata -> Jsonb,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ProviderType;

    workspace_providers (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        account_id -> Uuid,
        display_name -> Text,
        provider -> Text,
        provider_type -> ProviderType,
        encrypted_data -> Bytea,
        is_active -> Bool,
        metadata -> Jsonb,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_redactions (id) {
        id -> Uuid,
        detection_id -> Uuid,
        account_id -> Uuid,
        output_document_id -> Nullable<Uuid>,
        applied_report_blob_id -> Nullable<Uuid>,
        applied_report_expires_at -> Nullable<Timestamptz>,
        certificate_blob_id -> Nullable<Uuid>,
        certificate_expires_at -> Nullable<Timestamptz>,
        certificate_number -> Int4,
        created_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_review_approvals (review_id, account_id) {
        review_id -> Uuid,
        account_id -> Uuid,
        redaction_id -> Uuid,
        approved_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_review_assignees (review_id, account_id) {
        review_id -> Uuid,
        account_id -> Uuid,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspace_review_comments (id) {
        id -> Uuid,
        parent_id -> Nullable<Uuid>,
        review_id -> Uuid,
        author_account_id -> Uuid,
        body -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ReviewEventKind;

    workspace_review_events (id) {
        id -> Uuid,
        review_id -> Uuid,
        kind -> ReviewEventKind,
        actor_account_id -> Nullable<Uuid>,
        target -> Nullable<Jsonb>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::ReviewStatus;

    workspace_reviews (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        document_id -> Uuid,
        redaction_id -> Nullable<Uuid>,
        author_account_id -> Uuid,
        display_name -> Text,
        review_status -> ReviewStatus,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;
    use super::sql_types::WebhookEvent;
    use super::sql_types::WebhookStatus;

    workspace_webhooks (id) {
        id -> Uuid,
        workspace_id -> Uuid,
        display_name -> Text,
        description -> Text,
        url -> Text,
        events -> Array<Nullable<WebhookEvent>>,
        headers -> Jsonb,
        encrypted_secret -> Bytea,
        status -> WebhookStatus,
        last_success_at -> Nullable<Timestamptz>,
        last_failure_at -> Nullable<Timestamptz>,
        consecutive_failures -> Int4,
        created_by -> Uuid,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    use diesel::sql_types::*;

    workspaces (id) {
        id -> Uuid,
        display_name -> Text,
        handle -> Text,
        description -> Nullable<Text>,
        avatar_url -> Nullable<Text>,
        metadata -> Jsonb,
        settings -> Jsonb,
        created_by -> Uuid,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        deleted_at -> Nullable<Timestamptz>,
    }
}

diesel::joinable!(account_api_tokens -> accounts (account_id));
diesel::joinable!(account_identities -> accounts (account_id));
diesel::joinable!(account_notifications -> accounts (account_id));
diesel::joinable!(account_notifications -> workspaces (workspace_id));
diesel::joinable!(workspace_activities -> accounts (account_id));
diesel::joinable!(workspace_activities -> workspaces (workspace_id));
diesel::joinable!(workspace_assistant_jobs -> workspace_review_comments (comment_id));
diesel::joinable!(workspace_blobs -> workspaces (workspace_id));
diesel::joinable!(workspace_connection_schedule -> workspace_connections (connection_id));
diesel::joinable!(workspace_connection_syncs -> accounts (account_id));
diesel::joinable!(workspace_connection_syncs -> workspace_connections (connection_id));
diesel::joinable!(workspace_connections -> accounts (account_id));
diesel::joinable!(workspace_connections -> workspaces (workspace_id));
diesel::joinable!(workspace_detection_edits -> accounts (account_id));
diesel::joinable!(workspace_detection_edits -> workspace_detections (detection_id));
diesel::joinable!(workspace_detection_jobs -> workspace_detections (detection_id));
diesel::joinable!(workspace_detection_policy_versions -> workspace_detections (detection_id));
diesel::joinable!(workspace_detection_policy_versions -> workspace_policy_versions (policy_version_id));
diesel::joinable!(workspace_detections -> accounts (account_id));
diesel::joinable!(workspace_detections -> workspace_documents (input_document_id));
diesel::joinable!(workspace_detections -> workspaces (workspace_id));
diesel::joinable!(workspace_document_exports -> workspace_connections (connection_id));
diesel::joinable!(workspace_document_exports -> workspace_documents (document_id));
diesel::joinable!(workspace_document_imports -> workspace_connections (connection_id));
diesel::joinable!(workspace_document_imports -> workspace_documents (document_id));
diesel::joinable!(workspace_document_states -> workspace_detections (latest_detection_id));
diesel::joinable!(workspace_document_states -> workspace_documents (document_id));
diesel::joinable!(workspace_document_states -> workspace_redactions (approved_redaction_id));
diesel::joinable!(workspace_documents -> accounts (account_id));
diesel::joinable!(workspace_documents -> workspace_blobs (blob_id));
diesel::joinable!(workspace_documents -> workspaces (workspace_id));
diesel::joinable!(workspace_event_outbox -> accounts (account_id));
diesel::joinable!(workspace_event_outbox -> workspaces (workspace_id));
diesel::joinable!(workspace_invites -> workspaces (workspace_id));
diesel::joinable!(workspace_members -> workspaces (workspace_id));
diesel::joinable!(workspace_policies -> accounts (account_id));
diesel::joinable!(workspace_policies -> workspaces (workspace_id));
diesel::joinable!(workspace_policy_versions -> accounts (account_id));
diesel::joinable!(workspace_policy_versions -> workspaces (workspace_id));
diesel::joinable!(workspace_providers -> accounts (account_id));
diesel::joinable!(workspace_providers -> workspaces (workspace_id));
diesel::joinable!(workspace_redactions -> accounts (account_id));
diesel::joinable!(workspace_redactions -> workspace_detections (detection_id));
diesel::joinable!(workspace_redactions -> workspace_documents (output_document_id));
diesel::joinable!(workspace_review_approvals -> workspace_redactions (redaction_id));
diesel::joinable!(workspace_review_assignees -> accounts (account_id));
diesel::joinable!(workspace_review_assignees -> workspace_reviews (review_id));
diesel::joinable!(workspace_review_comments -> accounts (author_account_id));
diesel::joinable!(workspace_review_comments -> workspace_reviews (review_id));
diesel::joinable!(workspace_review_events -> accounts (actor_account_id));
diesel::joinable!(workspace_review_events -> workspace_reviews (review_id));
diesel::joinable!(workspace_reviews -> accounts (author_account_id));
diesel::joinable!(workspace_reviews -> workspace_redactions (redaction_id));
diesel::joinable!(workspace_reviews -> workspaces (workspace_id));
diesel::joinable!(workspace_webhooks -> accounts (created_by));
diesel::joinable!(workspace_webhooks -> workspaces (workspace_id));
diesel::joinable!(workspaces -> accounts (created_by));

diesel::allow_tables_to_appear_in_same_query!(
    account_api_tokens,
    account_identities,
    account_notifications,
    accounts,
    workspace_activities,
    workspace_assistant_jobs,
    workspace_blobs,
    workspace_connection_schedule,
    workspace_connection_syncs,
    workspace_connections,
    workspace_detection_edits,
    workspace_detection_jobs,
    workspace_detection_policy_versions,
    workspace_detections,
    workspace_document_exports,
    workspace_document_imports,
    workspace_document_states,
    workspace_documents,
    workspace_event_outbox,
    workspace_invites,
    workspace_members,
    workspace_policies,
    workspace_policy_versions,
    workspace_providers,
    workspace_redactions,
    workspace_review_approvals,
    workspace_review_assignees,
    workspace_review_comments,
    workspace_review_events,
    workspace_reviews,
    workspace_webhooks,
    workspaces,
);
