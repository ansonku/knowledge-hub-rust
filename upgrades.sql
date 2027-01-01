-- 遷移 backups.0002_pre_reset_source

-- 遷移 backups.0003_site_operations_and_counts
ALTER TABLE "backups_backupjob" ADD COLUMN "options" jsonb DEFAULT '{}'::jsonb NOT NULL;
ALTER TABLE "backups_backupjob" ALTER COLUMN "options" DROP DEFAULT;
ALTER TABLE "backups_backuprecord" ADD COLUMN "admins" integer NULL;
ALTER TABLE "backups_backuprecord" ADD COLUMN "documents" integer NULL;
ALTER TABLE "backups_backuprecord" ADD COLUMN "members" integer NULL;
-- 遷移 backups.0004_imported_backups
ALTER TABLE "backups_backuprecord" ADD COLUMN "imported_at" timestamp with time zone NULL;
ALTER TABLE "backups_backuprecord" ADD COLUMN "imported_from" varchar(255) DEFAULT '' NOT NULL;
ALTER TABLE "backups_backuprecord" ALTER COLUMN "imported_from" DROP DEFAULT;
-- 遷移 backups.0005_schedule
CREATE TABLE "backups_backupschedule" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "every" varchar(8) NOT NULL, "weekday" smallint NOT NULL CHECK ("weekday" >= 0), "day" smallint NOT NULL CHECK ("day" >= 0), "time" time NOT NULL, "updated_at" timestamp with time zone NULL, "handled_until" timestamp with time zone NULL, "next_run_at" timestamp with time zone NULL, "utc_offset_minutes" smallint NULL, "retries" smallint NOT NULL CHECK ("retries" >= 0), "retry_at" timestamp with time zone NULL, "last_run_at" timestamp with time zone NULL, "last_outcome" varchar(16) NOT NULL, "last_name" varchar(64) NOT NULL, "last_ok_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
ALTER TABLE "backups_backupschedule" ADD CONSTRAINT "backups_backupschedule_updated_by_id_8204df65_fk_users_user_id" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "backups_backupschedule_updated_by_id_8204df65" ON "backups_backupschedule" ("updated_by_id");
-- 遷移 backups.0006_schedule_keep
ALTER TABLE "backups_backupschedule" ADD COLUMN "keep" smallint DEFAULT 3 NOT NULL CHECK ("keep" >= 0);
ALTER TABLE "backups_backupschedule" ALTER COLUMN "keep" DROP DEFAULT;
ALTER TABLE "backups_backupschedule" ADD COLUMN "prune_now" boolean DEFAULT false NOT NULL;
ALTER TABLE "backups_backupschedule" ALTER COLUMN "prune_now" DROP DEFAULT;
-- 遷移 documents.0027_category_position
ALTER TABLE "documents_category" ADD COLUMN "position" integer DEFAULT 0 NOT NULL CHECK ("position" >= 0);
ALTER TABLE "documents_category" ALTER COLUMN "position" DROP DEFAULT;
UPDATE documents_category c SET position = n.position
  FROM (SELECT id, row_number() OVER (PARTITION BY parent_id ORDER BY name, id) - 1 AS position FROM documents_category) n WHERE n.id = c.id;
-- 遷移 documents.0028_cover_crop
ALTER TABLE "documents_document" ADD COLUMN "cover_crop" jsonb NULL;
-- 遷移 documents.0029_cover_ratio
UPDATE documents_document SET cover_crop = jsonb_build_object(
    'cx', (cover_crop->>'x')::int + (cover_crop->>'width')::int / 2,
    'cy', (cover_crop->>'y')::int + greatest(1, (cover_crop->>'width')::int * 3 / 4) / 2,
    'width', (cover_crop->>'width')::int) WHERE cover_crop->>'x' IS NOT NULL;
ALTER TABLE "documents_sitesettings" ADD COLUMN "cover_ratio" varchar(5) DEFAULT '4:3' NOT NULL;
ALTER TABLE "documents_sitesettings" ALTER COLUMN "cover_ratio" DROP DEFAULT;
-- 遷移 documents.0030_photo_taken_at
ALTER TABLE "documents_documentimage" ADD COLUMN "taken_at" timestamp with time zone NULL;
ALTER TABLE "documents_documentimage" ADD COLUMN "taken_offset" smallint NULL;
-- 遷移 documents.0031_public_wording
ALTER TABLE "documents_sitesettings" ADD COLUMN "content_kind" varchar(8) DEFAULT 'auto' NOT NULL;
ALTER TABLE "documents_sitesettings" ALTER COLUMN "content_kind" DROP DEFAULT;
ALTER TABLE "documents_sitesettings" ADD COLUMN "home_eyebrow" varchar(20) DEFAULT '' NOT NULL;
ALTER TABLE "documents_sitesettings" ALTER COLUMN "home_eyebrow" DROP DEFAULT;
ALTER TABLE "documents_sitesettings" ADD COLUMN "home_eyebrow_hidden" boolean DEFAULT false NOT NULL;
ALTER TABLE "documents_sitesettings" ALTER COLUMN "home_eyebrow_hidden" DROP DEFAULT;
-- 遷移 documents.0032_comments_enabled
ALTER TABLE "documents_document" ADD COLUMN "comments_enabled" boolean DEFAULT true NOT NULL;
ALTER TABLE "documents_document" ALTER COLUMN "comments_enabled" DROP DEFAULT;
-- 遷移 documents.0033_mistake_notebooks

-- 遷移 documents.0034_link_books

-- 遷移 clipper.0001_initial
CREATE TABLE "clipper_clipconnection" ("id" uuid NOT NULL PRIMARY KEY, "client" varchar(100) NOT NULL, "name" varchar(40) NOT NULL, "grant_id" varchar(64) NOT NULL, "expires_at" timestamp with time zone NOT NULL, "last_used_at" timestamp with time zone NULL, "created_at" timestamp with time zone NOT NULL, "user_id" uuid NOT NULL);
CREATE TABLE "clipper_clipdraft" ("id" uuid NOT NULL PRIMARY KEY, "created_at" timestamp with time zone NOT NULL, "connection_id" uuid NOT NULL, "document_id" uuid NULL);
CREATE TABLE "clipper_clipdraftimage" ("id" uuid NOT NULL PRIMARY KEY, "sha256" varchar(64) NOT NULL, "format" varchar(8) NOT NULL, "width" integer NOT NULL CHECK ("width" >= 0), "height" integer NOT NULL CHECK ("height" >= 0), "size" bigint NOT NULL CHECK ("size" >= 0), "draft_id" uuid NOT NULL);
CREATE TABLE "clipper_clippedarticle" ("document_id" uuid NOT NULL PRIMARY KEY, "url" varchar(2000) NOT NULL, "url_key" varchar(64) NOT NULL, "author" varchar(100) NOT NULL, "published_on" date NULL, "clipped_at" timestamp with time zone NOT NULL, "connection_id" uuid NULL);
CREATE TABLE "clipper_clipsettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE UNIQUE INDEX "clip_connection_name" ON "clipper_clipconnection" ("user_id", "client", (LOWER("name")));
CREATE UNIQUE INDEX "clip_connection_grant" ON "clipper_clipconnection" ("grant_id") WHERE NOT ("grant_id" = '');
ALTER TABLE "clipper_clipconnection" ADD CONSTRAINT "clipper_clipconnection_user_id_6006b08a_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "clipper_clipconnection_user_id_6006b08a" ON "clipper_clipconnection" ("user_id");
ALTER TABLE "clipper_clipdraft" ADD CONSTRAINT "clipper_clipdraft_connection_id_75dd85c6_fk_clipper_c" FOREIGN KEY ("connection_id") REFERENCES "clipper_clipconnection" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "clipper_clipdraft" ADD CONSTRAINT "clipper_clipdraft_document_id_5af7fb73_fk_documents_document_id" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "clipper_clipdraft_created_at_bb620ef4" ON "clipper_clipdraft" ("created_at");
CREATE INDEX "clipper_clipdraft_connection_id_75dd85c6" ON "clipper_clipdraft" ("connection_id");
CREATE INDEX "clipper_clipdraft_document_id_5af7fb73" ON "clipper_clipdraft" ("document_id");
ALTER TABLE "clipper_clipdraftimage" ADD CONSTRAINT "clipper_clipdraftima_draft_id_5fb7424c_fk_clipper_c" FOREIGN KEY ("draft_id") REFERENCES "clipper_clipdraft" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "clipper_clipdraftimage_draft_id_5fb7424c" ON "clipper_clipdraftimage" ("draft_id");
ALTER TABLE "clipper_clippedarticle" ADD CONSTRAINT "clipper_clippedartic_document_id_10e032cf_fk_documents" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "clipper_clippedarticle" ADD CONSTRAINT "clipper_clippedartic_connection_id_cdb94fec_fk_clipper_c" FOREIGN KEY ("connection_id") REFERENCES "clipper_clipconnection" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "clipper_clippedarticle_url_key_a411cbe8" ON "clipper_clippedarticle" ("url_key");
CREATE INDEX "clipper_clippedarticle_url_key_a411cbe8_like" ON "clipper_clippedarticle" ("url_key" varchar_pattern_ops);
CREATE INDEX "clipper_clippedarticle_connection_id_cdb94fec" ON "clipper_clippedarticle" ("connection_id");
ALTER TABLE "clipper_clipsettings" ADD CONSTRAINT "clipper_clipsettings_updated_by_id_3b96de91_fk_users_user_id" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "clipper_clipsettings_updated_by_id_3b96de91" ON "clipper_clipsettings" ("updated_by_id");
-- 遷移 clipper.0002_chrome
INSERT INTO allauth_idp_oidc_client (id, name, secret, scopes, type, grant_types, redirect_uris, cors_origins, response_types, skip_consent, created_at, default_scopes, allow_uri_wildcards)
  VALUES ('chrome-clipper', 'Chrome', '!' || left(translate(encode(sha256(gen_random_uuid()::text::bytea), 'base64'), '+/=', 'abc'), 40), 'clip', 'public',
          E'authorization_code\nrefresh_token', 'https://mbnlgpdmielkeelgephcgpcipgjkhaeb.chromiumapp.org/', '', 'code', false, now(), 'clip', false)
  ON CONFLICT (id) DO UPDATE SET name = excluded.name, type = excluded.type, secret = excluded.secret, scopes = excluded.scopes, default_scopes = excluded.default_scopes,
    grant_types = excluded.grant_types, response_types = excluded.response_types, redirect_uris = excluded.redirect_uris;
-- 遷移 comments.0001_initial
CREATE TABLE "comments_visitor" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "token_hash" varchar(64) NOT NULL UNIQUE, "name" varchar(20) NOT NULL, "trusted_at" timestamp with time zone NULL, "blocked_at" timestamp with time zone NULL, "created_at" timestamp with time zone NOT NULL, "last_seen_at" timestamp with time zone NOT NULL);
CREATE TABLE "comments_commentsettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "review" varchar(8) NOT NULL, "admin_name" varchar(8) NOT NULL, "blocked_words" text NOT NULL, "per_10_minutes" smallint NOT NULL CHECK ("per_10_minutes" >= 0), "per_day" smallint NOT NULL CHECK ("per_day" >= 0), "pending_limit" smallint NOT NULL CHECK ("pending_limit" >= 0), "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE TABLE "comments_comment" ("id" uuid NOT NULL PRIMARY KEY, "reply_to_deleted" boolean NOT NULL, "visitor_name" varchar(20) NOT NULL, "text" varchar(500) NOT NULL, "text_hash" varchar(64) NOT NULL, "has_link" boolean NOT NULL, "status" varchar(8) NOT NULL, "created_at" timestamp with time zone NOT NULL, "approved_at" timestamp with time zone NULL, "deleted_at" timestamp with time zone NULL, "approved_by_id" uuid NULL, "deleted_by_id" uuid NULL, "document_id" uuid NOT NULL, "parent_id" uuid NULL, "reply_to_id" uuid NULL, "user_id" uuid NULL, "visitor_id" bigint NULL, CONSTRAINT "comment_one_author" CHECK (("user_id" IS NULL OR "visitor_id" IS NULL)), CONSTRAINT "comment_reply_in_thread" CHECK (("reply_to_id" IS NULL OR "parent_id" IS NOT NULL)));
CREATE INDEX "comments_visitor_token_hash_d6471940_like" ON "comments_visitor" ("token_hash" varchar_pattern_ops);
ALTER TABLE "comments_commentsettings" ADD CONSTRAINT "comments_commentsett_updated_by_id_8d3eea90_fk_users_use" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "comments_commentsettings_updated_by_id_8d3eea90" ON "comments_commentsettings" ("updated_by_id");
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_approved_by_id_98543400_fk_users_user_id" FOREIGN KEY ("approved_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_deleted_by_id_32586d30_fk_users_user_id" FOREIGN KEY ("deleted_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_document_id_826fec63_fk_documents_document_id" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_parent_id_3e0802fb_fk_comments_comment_id" FOREIGN KEY ("parent_id") REFERENCES "comments_comment" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_reply_to_id_c5c704af_fk_comments_comment_id" FOREIGN KEY ("reply_to_id") REFERENCES "comments_comment" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_user_id_a1db4881_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "comments_comment" ADD CONSTRAINT "comments_comment_visitor_id_8be83e66_fk_comments_visitor_id" FOREIGN KEY ("visitor_id") REFERENCES "comments_visitor" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "comments_comment_approved_by_id_98543400" ON "comments_comment" ("approved_by_id");
CREATE INDEX "comments_comment_deleted_by_id_32586d30" ON "comments_comment" ("deleted_by_id");
CREATE INDEX "comments_comment_document_id_826fec63" ON "comments_comment" ("document_id");
CREATE INDEX "comments_comment_parent_id_3e0802fb" ON "comments_comment" ("parent_id");
CREATE INDEX "comments_comment_reply_to_id_c5c704af" ON "comments_comment" ("reply_to_id");
CREATE INDEX "comments_comment_user_id_a1db4881" ON "comments_comment" ("user_id");
CREATE INDEX "comments_comment_visitor_id_8be83e66" ON "comments_comment" ("visitor_id");
CREATE INDEX "comments_co_documen_2115fb_idx" ON "comments_comment" ("document_id", "status", "created_at");
CREATE INDEX "comments_co_status_08b9ef_idx" ON "comments_comment" ("status", "created_at");
CREATE INDEX "comments_co_deleted_7c1088_idx" ON "comments_comment" ("deleted_at");
-- 遷移 comments.0002_blocked_count
CREATE TABLE "comments_blockedcount" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "hour" timestamp with time zone NOT NULL, "reason" varchar(16) NOT NULL, "count" integer NOT NULL CHECK ("count" >= 0), CONSTRAINT "comment_blocked_hour_reason" UNIQUE ("hour", "reason"));
-- 遷移 documents.0035_pdf_documents
ALTER TABLE "documents_sitesettings" ADD COLUMN "pdf_max_mb" smallint NULL CHECK ("pdf_max_mb" >= 0);
ALTER TABLE "documents_version" ADD COLUMN "page_count" integer NULL CHECK ("page_count" >= 0);
-- 遷移 faces.0001_initial
CREATE TABLE "faces_facechange" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "kind" varchar(8) NOT NULL, "face_id" bigint NULL, "person_id" bigint NULL, "created_at" timestamp with time zone NOT NULL);
CREATE TABLE "faces_faceservicestate" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "seen_at" timestamp with time zone NULL, "ai_state" varchar(16) NOT NULL, "ai_detail" text NOT NULL, "ai_memory_bytes" bigint NULL, "ai_loaded" boolean NOT NULL);
CREATE TABLE "faces_face" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "x" double precision NOT NULL, "y" double precision NOT NULL, "width" double precision NOT NULL, "height" double precision NOT NULL, "landmarks" jsonb NOT NULL, "score" double precision NOT NULL, "size" integer NOT NULL CHECK ("size" >= 0), "blur" double precision NOT NULL, "yaw" double precision NOT NULL, "usable" boolean NOT NULL, "embedding" bytea NOT NULL, "detector" varchar(64) NOT NULL, "recognizer" varchar(64) NOT NULL, "manual" boolean NOT NULL, "state" varchar(10) NOT NULL, "suggested_score" double precision NULL, "second_score" double precision NULL, "confirmed_at" timestamp with time zone NULL, "created_at" timestamp with time zone NOT NULL, "confirmed_by_id" uuid NULL, "image_id" uuid NOT NULL);
CREATE TABLE "faces_facesettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "package" varchar(32) NOT NULL, "threshold" double precision NOT NULL, "margin" double precision NOT NULL, "min_size" smallint NOT NULL CHECK ("min_size" >= 0), "paused" boolean NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE TABLE "faces_imagefacestate" ("image_id" uuid NOT NULL PRIMARY KEY, "status" varchar(8) NOT NULL, "package" varchar(32) NOT NULL, "attempts" smallint NOT NULL CHECK ("attempts" >= 0), "next_attempt_at" timestamp with time zone NULL, "error" text NOT NULL, "processed_at" timestamp with time zone NOT NULL, "duration_ms" integer NULL CHECK ("duration_ms" >= 0));
CREATE TABLE "faces_person" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "name" varchar(60) NOT NULL UNIQUE, "hidden" boolean NOT NULL, "centroid" bytea NULL, "centroid_model" varchar(64) NOT NULL, "confirmed_count" integer NOT NULL CHECK ("confirmed_count" >= 0), "created_at" timestamp with time zone NOT NULL, "updated_at" timestamp with time zone NOT NULL, "cover_face_id" bigint NULL, "created_by_id" uuid NULL);
CREATE TABLE "faces_facejob" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "status" varchar(8) NOT NULL, "result" jsonb NOT NULL, "error" text NOT NULL, "created_at" timestamp with time zone NOT NULL, "finished_at" timestamp with time zone NULL, "requested_by_id" uuid NULL, "person_id" bigint NOT NULL);
ALTER TABLE "faces_face" ADD COLUMN "person_id" bigint NULL CONSTRAINT "faces_face_person_id_9a603471_fk_faces_person_id" REFERENCES "faces_person"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "faces_face_person_id_9a603471_fk_faces_person_id" IMMEDIATE;
ALTER TABLE "faces_face" ADD COLUMN "suggested_person_id" bigint NULL CONSTRAINT "faces_face_suggested_person_id_bcb736c9_fk_faces_person_id" REFERENCES "faces_person"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "faces_face_suggested_person_id_bcb736c9_fk_faces_person_id" IMMEDIATE;
CREATE TABLE "faces_facerejection" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "created_at" timestamp with time zone NOT NULL, "face_id" bigint NOT NULL, "person_id" bigint NOT NULL, CONSTRAINT "unique_face_rejection" UNIQUE ("face_id", "person_id"));
CREATE INDEX "faces_face_state_129ffe_idx" ON "faces_face" ("state");
CREATE INDEX "faces_face_person__c7dcd4_idx" ON "faces_face" ("person_id", "state");
ALTER TABLE "faces_face" ADD CONSTRAINT "faces_face_confirmed_by_id_87df9e48_fk_users_user_id" FOREIGN KEY ("confirmed_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "faces_face" ADD CONSTRAINT "faces_face_image_id_805cbecc_fk_documents_documentimage_id" FOREIGN KEY ("image_id") REFERENCES "documents_documentimage" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_face_confirmed_by_id_87df9e48" ON "faces_face" ("confirmed_by_id");
CREATE INDEX "faces_face_image_id_805cbecc" ON "faces_face" ("image_id");
ALTER TABLE "faces_facesettings" ADD CONSTRAINT "faces_facesettings_updated_by_id_1b34888e_fk_users_user_id" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_facesettings_updated_by_id_1b34888e" ON "faces_facesettings" ("updated_by_id");
ALTER TABLE "faces_imagefacestate" ADD CONSTRAINT "faces_imagefacestate_image_id_c0c1bd24_fk_documents" FOREIGN KEY ("image_id") REFERENCES "documents_documentimage" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_image_status_8e3fcf_idx" ON "faces_imagefacestate" ("status", "next_attempt_at");
CREATE INDEX "faces_image_process_96285b_idx" ON "faces_imagefacestate" ("processed_at");
ALTER TABLE "faces_person" ADD CONSTRAINT "faces_person_cover_face_id_e48fb6e1_fk_faces_face_id" FOREIGN KEY ("cover_face_id") REFERENCES "faces_face" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "faces_person" ADD CONSTRAINT "faces_person_created_by_id_a3fc3d40_fk_users_user_id" FOREIGN KEY ("created_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_person_name_0bb2a4db_like" ON "faces_person" ("name" varchar_pattern_ops);
CREATE INDEX "faces_person_cover_face_id_e48fb6e1" ON "faces_person" ("cover_face_id");
CREATE INDEX "faces_person_created_by_id_a3fc3d40" ON "faces_person" ("created_by_id");
ALTER TABLE "faces_facejob" ADD CONSTRAINT "faces_facejob_requested_by_id_41ab83bb_fk_users_user_id" FOREIGN KEY ("requested_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "faces_facejob" ADD CONSTRAINT "faces_facejob_person_id_6d137f2a_fk_faces_person_id" FOREIGN KEY ("person_id") REFERENCES "faces_person" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_facejob_requested_by_id_41ab83bb" ON "faces_facejob" ("requested_by_id");
CREATE INDEX "faces_facejob_person_id_6d137f2a" ON "faces_facejob" ("person_id");
CREATE INDEX "faces_face_person_id_9a603471" ON "faces_face" ("person_id");
CREATE INDEX "faces_face_suggested_person_id_bcb736c9" ON "faces_face" ("suggested_person_id");
ALTER TABLE "faces_facerejection" ADD CONSTRAINT "faces_facerejection_face_id_e9daa8b1_fk_faces_face_id" FOREIGN KEY ("face_id") REFERENCES "faces_face" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "faces_facerejection" ADD CONSTRAINT "faces_facerejection_person_id_59f4dafe_fk_faces_person_id" FOREIGN KEY ("person_id") REFERENCES "faces_person" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "faces_facerejection_face_id_e9daa8b1" ON "faces_facerejection" ("face_id");
CREATE INDEX "faces_facerejection_person_id_59f4dafe" ON "faces_facerejection" ("person_id");
-- 遷移 faces.0002_job_threshold
ALTER TABLE "faces_facejob" ADD COLUMN "threshold" double precision NULL;
-- 遷移 linkbooks.0001_link_books
CREATE TABLE "linkbooks_linkgroup" ("id" uuid NOT NULL PRIMARY KEY, "name" varchar(40) NOT NULL, "position" integer NOT NULL CHECK ("position" >= 0), "document_id" uuid NOT NULL);
CREATE TABLE "linkbooks_linkitem" ("id" uuid NOT NULL PRIMARY KEY, "title" varchar(240) NOT NULL, "purpose" varchar(300) NOT NULL, "url" varchar(2000) NOT NULL, "url_key" varchar(64) NOT NULL, "status" varchar(8) NOT NULL, "starred" boolean NOT NULL, "created_at" timestamp with time zone NOT NULL, "content_updated_at" timestamp with time zone NOT NULL, "revision" integer NOT NULL CHECK ("revision" >= 0), "deleted_at" timestamp with time zone NULL, "created_by_id" uuid NULL, "document_id" uuid NOT NULL, "group_id" uuid NULL);
CREATE TABLE "linkbooks_linkpreviousurl" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "url" varchar(2000) NOT NULL, "url_key" varchar(64) NOT NULL, "used_until" timestamp with time zone NOT NULL, "item_id" uuid NOT NULL);
CREATE TABLE "linkbooks_linksettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE UNIQUE INDEX "link_group_name" ON "linkbooks_linkgroup" ("document_id", (LOWER("name")));
CREATE INDEX "link_document_recent" ON "linkbooks_linkitem" ("document_id", "content_updated_at" DESC);
CREATE UNIQUE INDEX "link_one_per_address" ON "linkbooks_linkitem" ("url_key") WHERE "deleted_at" IS NULL;
ALTER TABLE "linkbooks_linkgroup" ADD CONSTRAINT "linkbooks_linkgroup_document_id_12211504_fk_documents" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linkgroup_document_id_12211504" ON "linkbooks_linkgroup" ("document_id");
ALTER TABLE "linkbooks_linkitem" ADD CONSTRAINT "linkbooks_linkitem_created_by_id_8df75c78_fk_users_user_id" FOREIGN KEY ("created_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "linkbooks_linkitem" ADD CONSTRAINT "linkbooks_linkitem_document_id_21a56c51_fk_documents" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "linkbooks_linkitem" ADD CONSTRAINT "linkbooks_linkitem_group_id_844ab5d7_fk_linkbooks_linkgroup_id" FOREIGN KEY ("group_id") REFERENCES "linkbooks_linkgroup" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linkitem_deleted_at_7d55db83" ON "linkbooks_linkitem" ("deleted_at");
CREATE INDEX "linkbooks_linkitem_created_by_id_8df75c78" ON "linkbooks_linkitem" ("created_by_id");
CREATE INDEX "linkbooks_linkitem_document_id_21a56c51" ON "linkbooks_linkitem" ("document_id");
CREATE INDEX "linkbooks_linkitem_group_id_844ab5d7" ON "linkbooks_linkitem" ("group_id");
ALTER TABLE "linkbooks_linkpreviousurl" ADD CONSTRAINT "linkbooks_linkprevio_item_id_a272cdd1_fk_linkbooks" FOREIGN KEY ("item_id") REFERENCES "linkbooks_linkitem" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linkpreviousurl_url_key_a9d598f3" ON "linkbooks_linkpreviousurl" ("url_key");
CREATE INDEX "linkbooks_linkpreviousurl_url_key_a9d598f3_like" ON "linkbooks_linkpreviousurl" ("url_key" varchar_pattern_ops);
CREATE INDEX "linkbooks_linkpreviousurl_item_id_a272cdd1" ON "linkbooks_linkpreviousurl" ("item_id");
ALTER TABLE "linkbooks_linksettings" ADD CONSTRAINT "linkbooks_linksettings_updated_by_id_7cf08467_fk_users_user_id" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linksettings_updated_by_id_7cf08467" ON "linkbooks_linksettings" ("updated_by_id");
-- 遷移 linkbooks.0002_connections
ALTER TABLE "linkbooks_linkitem" ADD COLUMN "sent_purpose" varchar(300) DEFAULT '' NOT NULL;
ALTER TABLE "linkbooks_linkitem" ALTER COLUMN "sent_purpose" DROP DEFAULT;
ALTER TABLE "linkbooks_linkitem" ADD COLUMN "sent_title" varchar(240) DEFAULT '' NOT NULL;
ALTER TABLE "linkbooks_linkitem" ALTER COLUMN "sent_title" DROP DEFAULT;
CREATE TABLE "linkbooks_linkconnection" ("id" uuid NOT NULL PRIMARY KEY, "client" varchar(100) NOT NULL, "name" varchar(40) NOT NULL, "grant_id" varchar(64) NOT NULL, "expires_at" timestamp with time zone NOT NULL, "last_used_at" timestamp with time zone NULL, "created_at" timestamp with time zone NOT NULL, "default_book_id" uuid NULL, "user_id" uuid NOT NULL);
CREATE TABLE "linkbooks_linkconnection_books" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "linkconnection_id" uuid NOT NULL, "document_id" uuid NOT NULL);
ALTER TABLE "linkbooks_linkitem" ADD COLUMN "connection_id" uuid NULL CONSTRAINT "linkbooks_linkitem_connection_id_42168850_fk_linkbooks" REFERENCES "linkbooks_linkconnection"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "linkbooks_linkitem_connection_id_42168850_fk_linkbooks" IMMEDIATE;
CREATE UNIQUE INDEX "link_connection_name" ON "linkbooks_linkconnection" ("user_id", "client", (LOWER("name")));
CREATE UNIQUE INDEX "link_connection_grant" ON "linkbooks_linkconnection" ("grant_id") WHERE NOT ("grant_id" = '');
ALTER TABLE "linkbooks_linkconnection" ADD CONSTRAINT "linkbooks_linkconnec_default_book_id_b108ba86_fk_documents" FOREIGN KEY ("default_book_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "linkbooks_linkconnection" ADD CONSTRAINT "linkbooks_linkconnection_user_id_c6e61ed6_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linkconnection_default_book_id_b108ba86" ON "linkbooks_linkconnection" ("default_book_id");
CREATE INDEX "linkbooks_linkconnection_user_id_c6e61ed6" ON "linkbooks_linkconnection" ("user_id");
ALTER TABLE "linkbooks_linkconnection_books" ADD CONSTRAINT "linkbooks_linkconnection_linkconnection_id_docume_1105dfa6_uniq" UNIQUE ("linkconnection_id", "document_id");
ALTER TABLE "linkbooks_linkconnection_books" ADD CONSTRAINT "linkbooks_linkconnec_linkconnection_id_b9a633cc_fk_linkbooks" FOREIGN KEY ("linkconnection_id") REFERENCES "linkbooks_linkconnection" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "linkbooks_linkconnection_books" ADD CONSTRAINT "linkbooks_linkconnec_document_id_08d23baf_fk_documents" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "linkbooks_linkconnection_books_linkconnection_id_b9a633cc" ON "linkbooks_linkconnection_books" ("linkconnection_id");
CREATE INDEX "linkbooks_linkconnection_books_document_id_08d23baf" ON "linkbooks_linkconnection_books" ("document_id");
CREATE INDEX "linkbooks_linkitem_connection_id_42168850" ON "linkbooks_linkitem" ("connection_id");
-- 遷移 linkbooks.0003_claude_code
INSERT INTO allauth_idp_oidc_client (id, name, secret, scopes, type, grant_types, redirect_uris, cors_origins, response_types, skip_consent, created_at, default_scopes, allow_uri_wildcards)
  VALUES ('claude-code', 'Claude Code', '!' || left(translate(encode(sha256(gen_random_uuid()::text::bytea), 'base64'), '+/=', 'abc'), 40), 'connect', 'public',
          E'authorization_code\nrefresh_token', E'http://localhost:47123/callback\nhttp://127.0.0.1:47123/callback', '', 'code', false, now(), 'connect', false)
  ON CONFLICT (id) DO UPDATE SET name = excluded.name, type = excluded.type, secret = excluded.secret, scopes = excluded.scopes, default_scopes = excluded.default_scopes,
    grant_types = excluded.grant_types, response_types = excluded.response_types, redirect_uris = excluded.redirect_uris;
-- 遷移 messaging.0001_initial
CREATE TABLE "messaging_alertstate" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "key" varchar(96) NOT NULL UNIQUE, "active" boolean NOT NULL, "since" timestamp with time zone NULL, "notified_at" timestamp with time zone NULL, "count" integer NOT NULL CHECK ("count" >= 0), "window_start" timestamp with time zone NULL);
CREATE TABLE "messaging_messengerstate" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "seen_at" timestamp with time zone NULL, "update_offset" bigint NOT NULL, "offset_bot" varchar(64) NOT NULL, "ignored" jsonb NOT NULL, "bot_status" varchar(16) NOT NULL, "last_error" text NOT NULL);
CREATE TABLE "messaging_linkcode" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "code_hash" varchar(64) NOT NULL UNIQUE, "created_at" timestamp with time zone NOT NULL, "expires_at" timestamp with time zone NOT NULL, "used_at" timestamp with time zone NULL, "used_by_telegram_id" bigint NULL, "user_id" uuid NOT NULL);
CREATE TABLE "messaging_notificationsettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "events" jsonb NOT NULL, "include_own" boolean NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE TABLE "messaging_telegramconfig" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "token_encrypted" text NOT NULL, "token_tail" varchar(4) NOT NULL, "bot_username" varchar(64) NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE TABLE "messaging_telegramlink" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "telegram_user_id" bigint NOT NULL UNIQUE, "chat_id" bigint NOT NULL, "display_name" varchar(128) NOT NULL, "username" varchar(64) NOT NULL, "bot_username" varchar(64) NOT NULL, "linked_at" timestamp with time zone NOT NULL, "user_id" uuid NOT NULL UNIQUE);
CREATE TABLE "messaging_outbox" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "chat_id" bigint NOT NULL, "event" varchar(48) NOT NULL, "summary" varchar(200) NOT NULL, "text" text NOT NULL, "status" varchar(8) NOT NULL, "attempts" smallint NOT NULL CHECK ("attempts" >= 0), "next_attempt_at" timestamp with time zone NOT NULL, "sent_at" timestamp with time zone NULL, "error" text NOT NULL, "created_at" timestamp with time zone NOT NULL, "user_id" uuid NULL);
CREATE INDEX "messaging_alertstate_key_cc1f5a77_like" ON "messaging_alertstate" ("key" varchar_pattern_ops);
ALTER TABLE "messaging_linkcode" ADD CONSTRAINT "messaging_linkcode_user_id_e28bc449_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "messaging_linkcode_code_hash_2086b577_like" ON "messaging_linkcode" ("code_hash" varchar_pattern_ops);
CREATE INDEX "messaging_linkcode_user_id_e28bc449" ON "messaging_linkcode" ("user_id");
ALTER TABLE "messaging_notificationsettings" ADD CONSTRAINT "messaging_notificati_updated_by_id_ab09dcc6_fk_users_use" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "messaging_notificationsettings_updated_by_id_ab09dcc6" ON "messaging_notificationsettings" ("updated_by_id");
ALTER TABLE "messaging_telegramconfig" ADD CONSTRAINT "messaging_telegramco_updated_by_id_824b6e3a_fk_users_use" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "messaging_telegramconfig_updated_by_id_824b6e3a" ON "messaging_telegramconfig" ("updated_by_id");
ALTER TABLE "messaging_telegramlink" ADD CONSTRAINT "messaging_telegramlink_user_id_d407bf2e_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "messaging_outbox" ADD CONSTRAINT "messaging_outbox_user_id_74cdd651_fk_users_user_id" FOREIGN KEY ("user_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "messaging_outbox_user_id_74cdd651" ON "messaging_outbox" ("user_id");
CREATE INDEX "messaging_o_status_ae20f5_idx" ON "messaging_outbox" ("status", "next_attempt_at");
CREATE INDEX "messaging_o_created_c9c851_idx" ON "messaging_outbox" ("created_at");
-- 遷移 messaging.0002_photo_uploads
ALTER TABLE "messaging_outbox" ADD COLUMN "markup" jsonb NULL;
ALTER TABLE "messaging_telegramconfig" ADD COLUMN "default_album_id" uuid NULL CONSTRAINT "messaging_telegramco_default_album_id_7f352e1c_fk_documents" REFERENCES "documents_document"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "messaging_telegramco_default_album_id_7f352e1c_fk_documents" IMMEDIATE;
ALTER TABLE "messaging_telegramconfig" ADD COLUMN "new_album_category_id" uuid NULL CONSTRAINT "messaging_telegramco_new_album_category_i_fbf7da17_fk_documents" REFERENCES "documents_category"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "messaging_telegramco_new_album_category_i_fbf7da17_fk_documents" IMMEDIATE;
ALTER TABLE "messaging_telegramconfig" ADD COLUMN "uploads_enabled" boolean DEFAULT true NOT NULL;
ALTER TABLE "messaging_telegramconfig" ALTER COLUMN "uploads_enabled" DROP DEFAULT;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "awaiting" varchar(16) DEFAULT '' NOT NULL;
ALTER TABLE "messaging_telegramlink" ALTER COLUMN "awaiting" DROP DEFAULT;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "awaiting_until" timestamp with time zone NULL;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "current_album_id" uuid NULL CONSTRAINT "messaging_telegramli_current_album_id_d110cab9_fk_documents" REFERENCES "documents_document"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "messaging_telegramli_current_album_id_d110cab9_fk_documents" IMMEDIATE;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "uploads_count" integer DEFAULT 0 NOT NULL CHECK ("uploads_count" >= 0);
ALTER TABLE "messaging_telegramlink" ALTER COLUMN "uploads_count" DROP DEFAULT;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "uploads_day" date NULL;
CREATE TABLE "messaging_pendingphoto" ("id" bigint NOT NULL PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, "group" varchar(64) NOT NULL, "file_id" varchar(256) NOT NULL, "file_size" bigint NULL, "as_file" boolean NOT NULL, "caption" varchar(1024) NOT NULL, "message_id" bigint NOT NULL, "received_at" timestamp with time zone NOT NULL, "link_id" bigint NOT NULL);
CREATE INDEX "messaging_telegramconfig_default_album_id_7f352e1c" ON "messaging_telegramconfig" ("default_album_id");
CREATE INDEX "messaging_telegramconfig_new_album_category_id_fbf7da17" ON "messaging_telegramconfig" ("new_album_category_id");
CREATE INDEX "messaging_telegramlink_current_album_id_d110cab9" ON "messaging_telegramlink" ("current_album_id");
ALTER TABLE "messaging_pendingphoto" ADD CONSTRAINT "messaging_pendingpho_link_id_34514954_fk_messaging" FOREIGN KEY ("link_id") REFERENCES "messaging_telegramlink" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "messaging_pendingphoto_link_id_34514954" ON "messaging_pendingphoto" ("link_id");
CREATE INDEX "messaging_p_group_b914d9_idx" ON "messaging_pendingphoto" ("group");
-- 遷移 messaging.0003_notebook_uploads
ALTER TABLE "messaging_telegramlink" ADD COLUMN "current_notebook_id" uuid NULL CONSTRAINT "messaging_telegramli_current_notebook_id_deabf395_fk_documents" REFERENCES "documents_document"("id") DEFERRABLE INITIALLY DEFERRED; SET CONSTRAINTS "messaging_telegramli_current_notebook_id_deabf395_fk_documents" IMMEDIATE;
ALTER TABLE "messaging_telegramlink" ADD COLUMN "uploads_to" varchar(8) DEFAULT 'album' NOT NULL;
ALTER TABLE "messaging_telegramlink" ALTER COLUMN "uploads_to" DROP DEFAULT;
CREATE INDEX "messaging_telegramlink_current_notebook_id_deabf395" ON "messaging_telegramlink" ("current_notebook_id");
-- 遷移 mistakes.0001_initial
CREATE TABLE "mistakes_mistakesettings" ("id" smallint NOT NULL PRIMARY KEY CHECK ("id" >= 0), "enabled" boolean NOT NULL, "updated_at" timestamp with time zone NULL, "updated_by_id" uuid NULL);
CREATE TABLE "mistakes_mistakeitem" ("id" uuid NOT NULL PRIMARY KEY, "position" integer NOT NULL CHECK ("position" >= 0), "stars" smallint NOT NULL CHECK ("stars" >= 0), "learned" boolean NOT NULL, "reason" varchar(12) NOT NULL, "note" text NOT NULL, "note_revision" integer NOT NULL CHECK ("note_revision" >= 0), "rotation" smallint NOT NULL CHECK ("rotation" >= 0), "created_at" timestamp with time zone NOT NULL, "updated_at" timestamp with time zone NOT NULL, "deleted_at" timestamp with time zone NULL, "created_by_id" uuid NULL, "document_id" uuid NOT NULL, "image_id" uuid NOT NULL, CONSTRAINT "mistake_stars" CHECK ("stars" <= 5), CONSTRAINT "mistake_rotation" CHECK ("rotation" IN (0, 90, 180, 270)));
ALTER TABLE "mistakes_mistakesettings" ADD CONSTRAINT "mistakes_mistakesett_updated_by_id_2123ac89_fk_users_use" FOREIGN KEY ("updated_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX "mistakes_mistakesettings_updated_by_id_2123ac89" ON "mistakes_mistakesettings" ("updated_by_id");
ALTER TABLE "mistakes_mistakeitem" ADD CONSTRAINT "mistakes_mistakeitem_created_by_id_b4f70c2e_fk_users_user_id" FOREIGN KEY ("created_by_id") REFERENCES "users_user" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "mistakes_mistakeitem" ADD CONSTRAINT "mistakes_mistakeitem_document_id_1fe9f92a_fk_documents" FOREIGN KEY ("document_id") REFERENCES "documents_document" ("id") DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE "mistakes_mistakeitem" ADD CONSTRAINT "mistakes_mistakeitem_image_id_41dcf403_fk_documents" FOREIGN KEY ("image_id") REFERENCES "documents_documentimage" ("id") DEFERRABLE INITIALLY DEFERRED;
CREATE UNIQUE INDEX "mistake_one_per_photo" ON "mistakes_mistakeitem" ("image_id") WHERE "deleted_at" IS NULL;
CREATE INDEX "mistakes_mistakeitem_deleted_at_deef75c5" ON "mistakes_mistakeitem" ("deleted_at");
CREATE INDEX "mistakes_mistakeitem_created_by_id_b4f70c2e" ON "mistakes_mistakeitem" ("created_by_id");
CREATE INDEX "mistakes_mistakeitem_document_id_1fe9f92a" ON "mistakes_mistakeitem" ("document_id");
CREATE INDEX "mistakes_mistakeitem_image_id_41dcf403" ON "mistakes_mistakeitem" ("image_id");
CREATE INDEX "mistake_document_position" ON "mistakes_mistakeitem" ("document_id", "position");
