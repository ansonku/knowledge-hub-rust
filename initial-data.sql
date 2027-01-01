SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;
COPY public.users_user (password, last_login, is_superuser, username, first_name, last_name, is_staff, is_active, date_joined, id, email, display_name, role, updated_at, activation_nonce, pending_activation, session_version) FROM stdin;
\.
COPY public.account_emailaddress (id, email, verified, "primary", user_id) FROM stdin;
\.
COPY public.account_emailconfirmation (id, created, sent, key, email_address_id) FROM stdin;
\.
COPY public.allauth_idp_oidc_client (id, name, secret, scopes, type, grant_types, redirect_uris, cors_origins, response_types, skip_consent, created_at, data, owner_id, default_scopes, allow_uri_wildcards) FROM stdin;
chrome-clipper	Chrome	!xHRVxnMg7BHxpUWAJKpK6HzwfMiBys7Pj8RNj5DM	clip	public	authorization_code\nrefresh_token	https://mbnlgpdmielkeelgephcgpcipgjkhaeb.chromiumapp.org/		code	f	2027-01-01 09:52:11.079998+00	\N	\N	clip	f
claude-code	Claude Code	!MF3aRyWA4DLsRXosVwDJ6MTRh6VhemIoLooVN9JF	connect	public	authorization_code\nrefresh_token	http://localhost:47123/callback\nhttp://127.0.0.1:47123/callback		code	f	2027-01-01 09:52:11.597712+00	\N	\N	connect	f
\.
COPY public.allauth_idp_oidc_token (id, type, hash, data, created_at, expires_at, scopes, client_id, user_id) FROM stdin;
\.
COPY public.auth_group (id, name) FROM stdin;
\.
COPY public.django_content_type (id, app_label, model) FROM stdin;
1	auth	permission
2	auth	group
3	contenttypes	contenttype
4	sessions	session
5	users	user
6	users	auditlog
7	users	setupstate
8	documents	category
9	documents	tag
10	documents	document
11	documents	version
12	documents	previewticket
13	documents	versionrestoreaudit
14	documents	documenttrashaudit
15	documents	pendingdocumentdeletion
16	documents	articlepublication
17	documents	articlepublicationaudit
18	documents	documentactivity
19	documents	documentview
20	documents	favorite
21	documents	sitesettings
22	documents	articleviewdaily
23	documents	featuredarticle
24	documents	documentimage
25	documents	versionimage
26	documents	documentvideo
27	documents	versionvideo
28	documents	versionlink
29	backups	backuprecord
30	backups	backupstate
31	backups	backupjob
32	backups	backupschedule
33	messaging	alertstate
34	messaging	messengerstate
35	messaging	linkcode
36	messaging	notificationsettings
37	messaging	telegramconfig
38	messaging	telegramlink
39	messaging	outbox
40	messaging	pendingphoto
41	faces	facechange
42	faces	faceservicestate
43	faces	face
44	faces	facesettings
45	faces	imagefacestate
46	faces	person
47	faces	facejob
48	faces	facerejection
49	comments	visitor
50	comments	commentsettings
51	comments	comment
52	comments	blockedcount
53	mistakes	mistakesettings
54	mistakes	mistakeitem
55	linkbooks	linkgroup
56	linkbooks	linkitem
57	linkbooks	linkpreviousurl
58	linkbooks	linksettings
59	linkbooks	linkconnection
60	clipper	clipconnection
61	clipper	clipdraft
62	clipper	clipdraftimage
63	clipper	clippedarticle
64	clipper	clipsettings
65	account	emailaddress
66	account	emailconfirmation
67	socialaccount	socialaccount
68	socialaccount	socialapp
69	socialaccount	socialtoken
70	mfa	authenticator
71	allauth_idp_oidc	client
72	allauth_idp_oidc	token
\.
COPY public.auth_permission (id, name, content_type_id, codename) FROM stdin;
1	Can add permission	1	add_permission
2	Can change permission	1	change_permission
3	Can delete permission	1	delete_permission
4	Can view permission	1	view_permission
5	Can add group	2	add_group
6	Can change group	2	change_group
7	Can delete group	2	delete_group
8	Can view group	2	view_group
9	Can add content type	3	add_contenttype
10	Can change content type	3	change_contenttype
11	Can delete content type	3	delete_contenttype
12	Can view content type	3	view_contenttype
13	Can add session	4	add_session
14	Can change session	4	change_session
15	Can delete session	4	delete_session
16	Can view session	4	view_session
17	Can add user	5	add_user
18	Can change user	5	change_user
19	Can delete user	5	delete_user
20	Can view user	5	view_user
21	Can add audit log	6	add_auditlog
22	Can change audit log	6	change_auditlog
23	Can delete audit log	6	delete_auditlog
24	Can view audit log	6	view_auditlog
25	Can add setup state	7	add_setupstate
26	Can change setup state	7	change_setupstate
27	Can delete setup state	7	delete_setupstate
28	Can view setup state	7	view_setupstate
29	Can add category	8	add_category
30	Can change category	8	change_category
31	Can delete category	8	delete_category
32	Can view category	8	view_category
33	Can add tag	9	add_tag
34	Can change tag	9	change_tag
35	Can delete tag	9	delete_tag
36	Can view tag	9	view_tag
37	Can add document	10	add_document
38	Can change document	10	change_document
39	Can delete document	10	delete_document
40	Can view document	10	view_document
41	Can add version	11	add_version
42	Can change version	11	change_version
43	Can delete version	11	delete_version
44	Can view version	11	view_version
45	Can add preview ticket	12	add_previewticket
46	Can change preview ticket	12	change_previewticket
47	Can delete preview ticket	12	delete_previewticket
48	Can view preview ticket	12	view_previewticket
49	Can add version restore audit	13	add_versionrestoreaudit
50	Can change version restore audit	13	change_versionrestoreaudit
51	Can delete version restore audit	13	delete_versionrestoreaudit
52	Can view version restore audit	13	view_versionrestoreaudit
53	Can add document trash audit	14	add_documenttrashaudit
54	Can change document trash audit	14	change_documenttrashaudit
55	Can delete document trash audit	14	delete_documenttrashaudit
56	Can view document trash audit	14	view_documenttrashaudit
57	Can add pending document deletion	15	add_pendingdocumentdeletion
58	Can change pending document deletion	15	change_pendingdocumentdeletion
59	Can delete pending document deletion	15	delete_pendingdocumentdeletion
60	Can view pending document deletion	15	view_pendingdocumentdeletion
61	Can add article publication	16	add_articlepublication
62	Can change article publication	16	change_articlepublication
63	Can delete article publication	16	delete_articlepublication
64	Can view article publication	16	view_articlepublication
65	Can add article publication audit	17	add_articlepublicationaudit
66	Can change article publication audit	17	change_articlepublicationaudit
67	Can delete article publication audit	17	delete_articlepublicationaudit
68	Can view article publication audit	17	view_articlepublicationaudit
69	Can add document activity	18	add_documentactivity
70	Can change document activity	18	change_documentactivity
71	Can delete document activity	18	delete_documentactivity
72	Can view document activity	18	view_documentactivity
73	Can add document view	19	add_documentview
74	Can change document view	19	change_documentview
75	Can delete document view	19	delete_documentview
76	Can view document view	19	view_documentview
77	Can add favorite	20	add_favorite
78	Can change favorite	20	change_favorite
79	Can delete favorite	20	delete_favorite
80	Can view favorite	20	view_favorite
81	Can add site settings	21	add_sitesettings
82	Can change site settings	21	change_sitesettings
83	Can delete site settings	21	delete_sitesettings
84	Can view site settings	21	view_sitesettings
85	Can add article view daily	22	add_articleviewdaily
86	Can change article view daily	22	change_articleviewdaily
87	Can delete article view daily	22	delete_articleviewdaily
88	Can view article view daily	22	view_articleviewdaily
89	Can add featured article	23	add_featuredarticle
90	Can change featured article	23	change_featuredarticle
91	Can delete featured article	23	delete_featuredarticle
92	Can view featured article	23	view_featuredarticle
93	Can add document image	24	add_documentimage
94	Can change document image	24	change_documentimage
95	Can delete document image	24	delete_documentimage
96	Can view document image	24	view_documentimage
97	Can add version image	25	add_versionimage
98	Can change version image	25	change_versionimage
99	Can delete version image	25	delete_versionimage
100	Can view version image	25	view_versionimage
101	Can add document video	26	add_documentvideo
102	Can change document video	26	change_documentvideo
103	Can delete document video	26	delete_documentvideo
104	Can view document video	26	view_documentvideo
105	Can add version video	27	add_versionvideo
106	Can change version video	27	change_versionvideo
107	Can delete version video	27	delete_versionvideo
108	Can view version video	27	view_versionvideo
109	Can add version link	28	add_versionlink
110	Can change version link	28	change_versionlink
111	Can delete version link	28	delete_versionlink
112	Can view version link	28	view_versionlink
113	Can add backup record	29	add_backuprecord
114	Can change backup record	29	change_backuprecord
115	Can delete backup record	29	delete_backuprecord
116	Can view backup record	29	view_backuprecord
117	Can add backup state	30	add_backupstate
118	Can change backup state	30	change_backupstate
119	Can delete backup state	30	delete_backupstate
120	Can view backup state	30	view_backupstate
121	Can add backup job	31	add_backupjob
122	Can change backup job	31	change_backupjob
123	Can delete backup job	31	delete_backupjob
124	Can view backup job	31	view_backupjob
125	Can add backup schedule	32	add_backupschedule
126	Can change backup schedule	32	change_backupschedule
127	Can delete backup schedule	32	delete_backupschedule
128	Can view backup schedule	32	view_backupschedule
129	Can add alert state	33	add_alertstate
130	Can change alert state	33	change_alertstate
131	Can delete alert state	33	delete_alertstate
132	Can view alert state	33	view_alertstate
133	Can add messenger state	34	add_messengerstate
134	Can change messenger state	34	change_messengerstate
135	Can delete messenger state	34	delete_messengerstate
136	Can view messenger state	34	view_messengerstate
137	Can add link code	35	add_linkcode
138	Can change link code	35	change_linkcode
139	Can delete link code	35	delete_linkcode
140	Can view link code	35	view_linkcode
141	Can add notification settings	36	add_notificationsettings
142	Can change notification settings	36	change_notificationsettings
143	Can delete notification settings	36	delete_notificationsettings
144	Can view notification settings	36	view_notificationsettings
145	Can add telegram config	37	add_telegramconfig
146	Can change telegram config	37	change_telegramconfig
147	Can delete telegram config	37	delete_telegramconfig
148	Can view telegram config	37	view_telegramconfig
149	Can add telegram link	38	add_telegramlink
150	Can change telegram link	38	change_telegramlink
151	Can delete telegram link	38	delete_telegramlink
152	Can view telegram link	38	view_telegramlink
153	Can add outbox	39	add_outbox
154	Can change outbox	39	change_outbox
155	Can delete outbox	39	delete_outbox
156	Can view outbox	39	view_outbox
157	Can add pending photo	40	add_pendingphoto
158	Can change pending photo	40	change_pendingphoto
159	Can delete pending photo	40	delete_pendingphoto
160	Can view pending photo	40	view_pendingphoto
161	Can add face change	41	add_facechange
162	Can change face change	41	change_facechange
163	Can delete face change	41	delete_facechange
164	Can view face change	41	view_facechange
165	Can add face service state	42	add_faceservicestate
166	Can change face service state	42	change_faceservicestate
167	Can delete face service state	42	delete_faceservicestate
168	Can view face service state	42	view_faceservicestate
169	Can add face	43	add_face
170	Can change face	43	change_face
171	Can delete face	43	delete_face
172	Can view face	43	view_face
173	Can add face settings	44	add_facesettings
174	Can change face settings	44	change_facesettings
175	Can delete face settings	44	delete_facesettings
176	Can view face settings	44	view_facesettings
177	Can add image face state	45	add_imagefacestate
178	Can change image face state	45	change_imagefacestate
179	Can delete image face state	45	delete_imagefacestate
180	Can view image face state	45	view_imagefacestate
181	Can add person	46	add_person
182	Can change person	46	change_person
183	Can delete person	46	delete_person
184	Can view person	46	view_person
185	Can add face job	47	add_facejob
186	Can change face job	47	change_facejob
187	Can delete face job	47	delete_facejob
188	Can view face job	47	view_facejob
189	Can add face rejection	48	add_facerejection
190	Can change face rejection	48	change_facerejection
191	Can delete face rejection	48	delete_facerejection
192	Can view face rejection	48	view_facerejection
193	Can add visitor	49	add_visitor
194	Can change visitor	49	change_visitor
195	Can delete visitor	49	delete_visitor
196	Can view visitor	49	view_visitor
197	Can add comment settings	50	add_commentsettings
198	Can change comment settings	50	change_commentsettings
199	Can delete comment settings	50	delete_commentsettings
200	Can view comment settings	50	view_commentsettings
201	Can add comment	51	add_comment
202	Can change comment	51	change_comment
203	Can delete comment	51	delete_comment
204	Can view comment	51	view_comment
205	Can add blocked count	52	add_blockedcount
206	Can change blocked count	52	change_blockedcount
207	Can delete blocked count	52	delete_blockedcount
208	Can view blocked count	52	view_blockedcount
209	Can add mistake settings	53	add_mistakesettings
210	Can change mistake settings	53	change_mistakesettings
211	Can delete mistake settings	53	delete_mistakesettings
212	Can view mistake settings	53	view_mistakesettings
213	Can add mistake item	54	add_mistakeitem
214	Can change mistake item	54	change_mistakeitem
215	Can delete mistake item	54	delete_mistakeitem
216	Can view mistake item	54	view_mistakeitem
217	Can add link group	55	add_linkgroup
218	Can change link group	55	change_linkgroup
219	Can delete link group	55	delete_linkgroup
220	Can view link group	55	view_linkgroup
221	Can add link item	56	add_linkitem
222	Can change link item	56	change_linkitem
223	Can delete link item	56	delete_linkitem
224	Can view link item	56	view_linkitem
225	Can add link previous url	57	add_linkpreviousurl
226	Can change link previous url	57	change_linkpreviousurl
227	Can delete link previous url	57	delete_linkpreviousurl
228	Can view link previous url	57	view_linkpreviousurl
229	Can add link settings	58	add_linksettings
230	Can change link settings	58	change_linksettings
231	Can delete link settings	58	delete_linksettings
232	Can view link settings	58	view_linksettings
233	Can add link connection	59	add_linkconnection
234	Can change link connection	59	change_linkconnection
235	Can delete link connection	59	delete_linkconnection
236	Can view link connection	59	view_linkconnection
237	Can add clip connection	60	add_clipconnection
238	Can change clip connection	60	change_clipconnection
239	Can delete clip connection	60	delete_clipconnection
240	Can view clip connection	60	view_clipconnection
241	Can add clip draft	61	add_clipdraft
242	Can change clip draft	61	change_clipdraft
243	Can delete clip draft	61	delete_clipdraft
244	Can view clip draft	61	view_clipdraft
245	Can add clip draft image	62	add_clipdraftimage
246	Can change clip draft image	62	change_clipdraftimage
247	Can delete clip draft image	62	delete_clipdraftimage
248	Can view clip draft image	62	view_clipdraftimage
249	Can add clipped article	63	add_clippedarticle
250	Can change clipped article	63	change_clippedarticle
251	Can delete clipped article	63	delete_clippedarticle
252	Can view clipped article	63	view_clippedarticle
253	Can add clip settings	64	add_clipsettings
254	Can change clip settings	64	change_clipsettings
255	Can delete clip settings	64	delete_clipsettings
256	Can view clip settings	64	view_clipsettings
257	Can add email address	65	add_emailaddress
258	Can change email address	65	change_emailaddress
259	Can delete email address	65	delete_emailaddress
260	Can view email address	65	view_emailaddress
261	Can add email confirmation	66	add_emailconfirmation
262	Can change email confirmation	66	change_emailconfirmation
263	Can delete email confirmation	66	delete_emailconfirmation
264	Can view email confirmation	66	view_emailconfirmation
265	Can add social account	67	add_socialaccount
266	Can change social account	67	change_socialaccount
267	Can delete social account	67	delete_socialaccount
268	Can view social account	67	view_socialaccount
269	Can add social application	68	add_socialapp
270	Can change social application	68	change_socialapp
271	Can delete social application	68	delete_socialapp
272	Can view social application	68	view_socialapp
273	Can add social application token	69	add_socialtoken
274	Can change social application token	69	change_socialtoken
275	Can delete social application token	69	delete_socialtoken
276	Can view social application token	69	view_socialtoken
277	Can add authenticator	70	add_authenticator
278	Can change authenticator	70	change_authenticator
279	Can delete authenticator	70	delete_authenticator
280	Can view authenticator	70	view_authenticator
281	Can add client	71	add_client
282	Can change client	71	change_client
283	Can delete client	71	delete_client
284	Can view client	71	view_client
285	Can add token	72	add_token
286	Can change token	72	change_token
287	Can delete token	72	delete_token
288	Can view token	72	view_token
\.
COPY public.auth_group_permissions (id, group_id, permission_id) FROM stdin;
\.
COPY public.backups_backupjob (id, kind, status, step, source, name, error, created_at, started_at, finished_at, requested_by_id, options) FROM stdin;
\.
COPY public.backups_backuprecord (id, name, kind, source, actor, created_at, hub_version, revision, db_bytes, file_count, file_bytes, frees_bytes, mode, admins, documents, members, imported_at, imported_from) FROM stdin;
\.
COPY public.backups_backupschedule (id, enabled, every, weekday, day, "time", updated_at, handled_until, next_run_at, utc_offset_minutes, retries, retry_at, last_run_at, last_outcome, last_name, last_ok_at, updated_by_id, keep, prune_now) FROM stdin;
\.
COPY public.backups_backupstate (id, scanned_at, used_bytes, disk_total_bytes, disk_free_bytes, worker_seen_at) FROM stdin;
\.
COPY public.clipper_clipconnection (id, client, name, grant_id, expires_at, last_used_at, created_at, user_id) FROM stdin;
\.
COPY public.documents_category (id, name, parent_id, color, description, "position") FROM stdin;
\.
COPY public.documents_document (id, title, format, is_trashed, created_at, updated_at, category_id, created_by_id, current_version_id, trashed_at, gallery_layout, presentation, cover_image_id, html_mode, cover_crop, comments_enabled) FROM stdin;
\.
COPY public.clipper_clipdraft (id, created_at, connection_id, document_id) FROM stdin;
\.
COPY public.clipper_clipdraftimage (id, sha256, format, width, height, size, draft_id) FROM stdin;
\.
COPY public.clipper_clippedarticle (document_id, url, url_key, author, published_on, clipped_at, connection_id) FROM stdin;
\.
COPY public.clipper_clipsettings (id, enabled, updated_at, updated_by_id) FROM stdin;
\.
COPY public.comments_blockedcount (id, hour, reason, count) FROM stdin;
\.
COPY public.comments_visitor (id, token_hash, name, trusted_at, blocked_at, created_at, last_seen_at) FROM stdin;
\.
COPY public.comments_comment (id, reply_to_deleted, visitor_name, text, text_hash, has_link, status, created_at, approved_at, deleted_at, approved_by_id, deleted_by_id, document_id, parent_id, reply_to_id, user_id, visitor_id) FROM stdin;
\.
COPY public.comments_commentsettings (id, enabled, review, admin_name, blocked_words, per_10_minutes, per_day, pending_limit, updated_at, updated_by_id) FROM stdin;
\.
COPY public.django_migrations (id, app, name, applied) FROM stdin;
1	contenttypes	0001_initial	2027-01-01 09:52:09.753075+00
2	contenttypes	0002_remove_content_type_name	2027-01-01 09:52:09.75637+00
3	auth	0001_initial	2027-01-01 09:52:09.774962+00
4	auth	0002_alter_permission_name_max_length	2027-01-01 09:52:09.777968+00
5	auth	0003_alter_user_email_max_length	2027-01-01 09:52:09.801704+00
6	auth	0004_alter_user_username_opts	2027-01-01 09:52:09.804097+00
7	auth	0005_alter_user_last_login_null	2027-01-01 09:52:09.806307+00
8	auth	0006_require_contenttypes_0002	2027-01-01 09:52:09.80703+00
9	auth	0007_alter_validators_add_error_messages	2027-01-01 09:52:09.809049+00
10	auth	0008_alter_user_username_max_length	2027-01-01 09:52:09.810799+00
11	auth	0009_alter_user_last_name_max_length	2027-01-01 09:52:09.812489+00
12	auth	0010_alter_group_name_max_length	2027-01-01 09:52:09.815098+00
13	auth	0011_update_proxy_permissions	2027-01-01 09:52:09.817348+00
14	auth	0012_alter_user_first_name_max_length	2027-01-01 09:52:09.819059+00
15	users	0001_initial	2027-01-01 09:52:09.829335+00
16	account	0001_initial	2027-01-01 09:52:09.839676+00
17	account	0002_email_max_length	2027-01-01 09:52:09.843044+00
18	account	0003_alter_emailaddress_create_unique_verified_email	2027-01-01 09:52:09.863232+00
19	account	0004_alter_emailaddress_drop_unique_email	2027-01-01 09:52:09.928635+00
20	account	0005_emailaddress_idx_upper_email	2027-01-01 09:52:09.93273+00
21	account	0006_emailaddress_lower	2027-01-01 09:52:09.93899+00
22	account	0007_emailaddress_idx_email	2027-01-01 09:52:09.944717+00
23	account	0008_emailaddress_unique_primary_email_fixup	2027-01-01 09:52:09.948927+00
24	account	0009_emailaddress_unique_primary_email	2027-01-01 09:52:09.952395+00
25	allauth_idp_oidc	0001_initial	2027-01-01 09:52:09.965146+00
26	allauth_idp_oidc	0002_client_default_scopes	2027-01-01 09:52:09.96869+00
27	allauth_idp_oidc	0003_client_allow_uri_wildcards	2027-01-01 09:52:09.972103+00
28	backups	0001_initial	2027-01-01 09:52:10.004676+00
29	backups	0002_pre_reset_source	2027-01-01 09:52:10.009002+00
30	backups	0003_site_operations_and_counts	2027-01-01 09:52:10.021395+00
31	backups	0004_imported_backups	2027-01-01 09:52:10.040666+00
32	backups	0005_schedule	2027-01-01 09:52:10.050912+00
33	backups	0006_schedule_keep	2027-01-01 09:52:10.059253+00
34	documents	0001_initial	2027-01-01 09:52:10.097602+00
35	documents	0002_version_path_length	2027-01-01 09:52:10.106157+00
36	documents	0003_previewticket	2027-01-01 09:52:10.11786+00
37	documents	0004_previewticket_allow_historical_versionrestoreaudit	2027-01-01 09:52:10.133932+00
38	documents	0005_documenttrashaudit_pendingdocumentdeletion_and_more	2027-01-01 09:52:10.187531+00
39	documents	0006_article_publication	2027-01-01 09:52:10.205387+00
40	documents	0007_workspace_favorites_views_activity	2027-01-01 09:52:10.242105+00
41	documents	0008_backfill_document_activity	2027-01-01 09:52:10.258082+00
42	documents	0009_site_settings	2027-01-01 09:52:10.270431+00
43	documents	0010_collection_colors	2027-01-01 09:52:10.280999+00
44	documents	0011_article_view_daily	2027-01-01 09:52:10.308292+00
45	documents	0012_featured_articles	2027-01-01 09:52:10.325343+00
46	documents	0013_site_notice	2027-01-01 09:52:10.37277+00
47	documents	0014_document_images	2027-01-01 09:52:10.41853+00
48	documents	0015_deletable_versions	2027-01-01 09:52:10.520649+00
49	documents	0016_document_videos	2027-01-01 09:52:10.573063+00
50	documents	0017_document_presentation	2027-01-01 09:52:10.594273+00
51	documents	0018_gallery_settings	2027-01-01 09:52:10.636566+00
52	documents	0019_lightbox_reduced_motion	2027-01-01 09:52:10.644986+00
53	documents	0020_version_links	2027-01-01 09:52:10.671986+00
54	documents	0021_lightbox_interval	2027-01-01 09:52:10.681562+00
55	documents	0022_document_cover	2027-01-01 09:52:10.694753+00
56	documents	0023_storage_limit	2027-01-01 09:52:10.703482+00
57	documents	0024_file_limits	2027-01-01 09:52:10.736862+00
58	documents	0025_require_admin_mfa	2027-01-01 09:52:10.746899+00
59	documents	0026_html_run	2027-01-01 09:52:10.802995+00
60	documents	0027_category_position	2027-01-01 09:52:10.817041+00
61	documents	0028_cover_crop	2027-01-01 09:52:10.827001+00
62	documents	0029_cover_ratio	2027-01-01 09:52:10.8458+00
63	documents	0030_photo_taken_at	2027-01-01 09:52:10.864837+00
64	documents	0031_public_wording	2027-01-01 09:52:10.889074+00
65	documents	0032_comments_enabled	2027-01-01 09:52:10.899469+00
66	documents	0033_mistake_notebooks	2027-01-01 09:52:10.914247+00
67	documents	0034_link_books	2027-01-01 09:52:10.966344+00
68	clipper	0001_initial	2027-01-01 09:52:11.067847+00
69	clipper	0002_chrome	2027-01-01 09:52:11.080754+00
70	comments	0001_initial	2027-01-01 09:52:11.120634+00
71	comments	0002_blocked_count	2027-01-01 09:52:11.123336+00
72	documents	0035_pdf_documents	2027-01-01 09:52:11.191809+00
73	faces	0001_initial	2027-01-01 09:52:11.356513+00
74	faces	0002_job_threshold	2027-01-01 09:52:11.368995+00
75	linkbooks	0001_link_books	2027-01-01 09:52:11.475678+00
76	linkbooks	0002_connections	2027-01-01 09:52:11.578789+00
77	linkbooks	0003_claude_code	2027-01-01 09:52:11.598091+00
78	messaging	0001_initial	2027-01-01 09:52:11.708868+00
79	messaging	0002_photo_uploads	2027-01-01 09:52:11.945855+00
80	messaging	0003_notebook_uploads	2027-01-01 09:52:11.990107+00
81	mfa	0001_initial	2027-01-01 09:52:12.01834+00
82	mfa	0002_authenticator_timestamps	2027-01-01 09:52:12.056079+00
83	mfa	0003_authenticator_type_uniq	2027-01-01 09:52:12.102438+00
84	mistakes	0001_initial	2027-01-01 09:52:12.148896+00
85	sessions	0001_initial	2027-01-01 09:52:12.15227+00
86	socialaccount	0001_initial	2027-01-01 09:52:12.211581+00
87	socialaccount	0002_token_max_lengths	2027-01-01 09:52:12.234236+00
88	socialaccount	0003_extra_data_default_dict	2027-01-01 09:52:12.24906+00
89	socialaccount	0004_app_provider_id_settings	2027-01-01 09:52:12.270816+00
90	socialaccount	0005_socialtoken_nullable_app	2027-01-01 09:52:12.299617+00
91	socialaccount	0006_alter_socialaccount_extra_data	2027-01-01 09:52:12.319268+00
92	users	0002_account_lifecycle	2027-01-01 09:52:12.409062+00
93	users	0003_setup_state	2027-01-01 09:52:12.411449+00
\.
COPY public.django_session (session_key, session_data, expire_date) FROM stdin;
\.
COPY public.documents_version (id, number, path, filename, sha256, size, note, source, created_at, created_by_id, document_id, restored_from_id, search_text, restored_from_number, page_count) FROM stdin;
\.
COPY public.documents_articlepublication (document_id, title, format, body, search_text, published_at, version_id) FROM stdin;
\.
COPY public.documents_articlepublicationaudit (id, document_id, version_id, version_number, title, action, created_at, actor_id) FROM stdin;
\.
COPY public.documents_articleviewdaily (id, day, count, document_id) FROM stdin;
\.
COPY public.documents_tag (id, name) FROM stdin;
\.
COPY public.documents_document_tags (id, document_id, tag_id) FROM stdin;
\.
COPY public.documents_documentactivity (id, action, version_number, detail, created_at, actor_id, document_id) FROM stdin;
\.
COPY public.documents_documentimage (id, sha256, format, width, height, size, created_at, uploaded_at, created_by_id, document_id, taken_at, taken_offset) FROM stdin;
\.
COPY public.documents_documenttrashaudit (id, document_id, title, action, version_count, created_at, actor_id) FROM stdin;
\.
COPY public.documents_documentvideo (id, sha256, format, size, created_at, uploaded_at, created_by_id, document_id) FROM stdin;
\.
COPY public.documents_documentview (id, viewed_at, document_id, user_id) FROM stdin;
\.
COPY public.documents_favorite (id, created_at, document_id, user_id) FROM stdin;
\.
COPY public.documents_featuredarticle (document_id, "position", created_at) FROM stdin;
\.
COPY public.documents_pendingdocumentdeletion (document_id, created_at) FROM stdin;
\.
COPY public.documents_previewticket (digest, session_version, expires_at, user_id, version_id, allow_historical, public) FROM stdin;
\.
COPY public.documents_sitesettings (id, name, tagline, updated_at, updated_by_id, notice_enabled, notice_ends_at, notice_level, notice_link, notice_starts_at, notice_text, notice_updated_at, gallery_layout, lightbox_backdrop, lightbox_effect, lightbox_speed, member_download, lightbox_reduced_motion, lightbox_interval, storage_limit, html_max_mb, image_max_mb, markdown_max_mb, video_max_mb, require_admin_mfa, html_run_enabled, cover_ratio, content_kind, home_eyebrow, home_eyebrow_hidden, pdf_max_mb) FROM stdin;
\.
COPY public.documents_versionimage (id, image_id, version_id) FROM stdin;
\.
COPY public.documents_versionlink (id, target_id, version_id) FROM stdin;
\.
COPY public.documents_versionrestoreaudit (id, created_at, actor_id, document_id, new_version_id, previous_version_id, restored_from_id, new_number, previous_number, restored_from_number) FROM stdin;
\.
COPY public.documents_versionvideo (id, version_id, video_id) FROM stdin;
\.
COPY public.faces_face (id, x, y, width, height, landmarks, score, size, blur, yaw, usable, embedding, detector, recognizer, manual, state, suggested_score, second_score, confirmed_at, created_at, confirmed_by_id, image_id, person_id, suggested_person_id) FROM stdin;
\.
COPY public.faces_facechange (id, kind, face_id, person_id, created_at) FROM stdin;
\.
COPY public.faces_person (id, name, hidden, centroid, centroid_model, confirmed_count, created_at, updated_at, cover_face_id, created_by_id) FROM stdin;
\.
COPY public.faces_facejob (id, status, result, error, created_at, finished_at, requested_by_id, person_id, threshold) FROM stdin;
\.
COPY public.faces_facerejection (id, created_at, face_id, person_id) FROM stdin;
\.
COPY public.faces_faceservicestate (id, seen_at, ai_state, ai_detail, ai_memory_bytes, ai_loaded) FROM stdin;
\.
COPY public.faces_facesettings (id, enabled, package, threshold, margin, min_size, paused, updated_at, updated_by_id) FROM stdin;
\.
COPY public.faces_imagefacestate (image_id, status, package, attempts, next_attempt_at, error, processed_at, duration_ms) FROM stdin;
\.
COPY public.hub_security_cache (cache_key, value, expires) FROM stdin;
\.
COPY public.linkbooks_linkconnection (id, client, name, grant_id, expires_at, last_used_at, created_at, default_book_id, user_id) FROM stdin;
\.
COPY public.linkbooks_linkconnection_books (id, linkconnection_id, document_id) FROM stdin;
\.
COPY public.linkbooks_linkgroup (id, name, "position", document_id) FROM stdin;
\.
COPY public.linkbooks_linkitem (id, title, purpose, url, url_key, status, starred, created_at, content_updated_at, revision, deleted_at, created_by_id, document_id, group_id, sent_purpose, sent_title, connection_id) FROM stdin;
\.
COPY public.linkbooks_linkpreviousurl (id, url, url_key, used_until, item_id) FROM stdin;
\.
COPY public.linkbooks_linksettings (id, enabled, updated_at, updated_by_id) FROM stdin;
\.
COPY public.messaging_alertstate (id, key, active, since, notified_at, count, window_start) FROM stdin;
\.
COPY public.messaging_linkcode (id, code_hash, created_at, expires_at, used_at, used_by_telegram_id, user_id) FROM stdin;
\.
COPY public.messaging_messengerstate (id, seen_at, update_offset, offset_bot, ignored, bot_status, last_error) FROM stdin;
\.
COPY public.messaging_notificationsettings (id, events, include_own, updated_at, updated_by_id) FROM stdin;
\.
COPY public.messaging_outbox (id, chat_id, event, summary, text, status, attempts, next_attempt_at, sent_at, error, created_at, user_id, markup) FROM stdin;
\.
COPY public.messaging_telegramlink (id, telegram_user_id, chat_id, display_name, username, bot_username, linked_at, user_id, awaiting, awaiting_until, current_album_id, uploads_count, uploads_day, current_notebook_id, uploads_to) FROM stdin;
\.
COPY public.messaging_pendingphoto (id, "group", file_id, file_size, as_file, caption, message_id, received_at, link_id) FROM stdin;
\.
COPY public.messaging_telegramconfig (id, token_encrypted, token_tail, bot_username, updated_at, updated_by_id, default_album_id, new_album_category_id, uploads_enabled) FROM stdin;
\.
COPY public.mfa_authenticator (id, type, data, user_id, created_at, last_used_at) FROM stdin;
\.
COPY public.mistakes_mistakeitem (id, "position", stars, learned, reason, note, note_revision, rotation, created_at, updated_at, deleted_at, created_by_id, document_id, image_id) FROM stdin;
\.
COPY public.mistakes_mistakesettings (id, enabled, updated_at, updated_by_id) FROM stdin;
\.
COPY public.socialaccount_socialaccount (id, provider, uid, last_login, date_joined, extra_data, user_id) FROM stdin;
\.
COPY public.socialaccount_socialapp (id, provider, name, client_id, secret, key, provider_id, settings) FROM stdin;
\.
COPY public.socialaccount_socialtoken (id, token, token_secret, expires_at, account_id, app_id) FROM stdin;
\.
COPY public.users_auditlog (id, action, metadata, created_at, actor_id, target_id) FROM stdin;
\.
COPY public.users_setupstate (id, opened_at, code_hash, completed_at) FROM stdin;
\.
COPY public.users_user_groups (id, user_id, group_id) FROM stdin;
\.
COPY public.users_user_user_permissions (id, user_id, permission_id) FROM stdin;
\.
SELECT pg_catalog.setval('public.account_emailaddress_id_seq', 1, false);
SELECT pg_catalog.setval('public.account_emailconfirmation_id_seq', 1, false);
SELECT pg_catalog.setval('public.allauth_idp_oidc_token_id_seq', 1, false);
SELECT pg_catalog.setval('public.auth_group_id_seq', 1, false);
SELECT pg_catalog.setval('public.auth_group_permissions_id_seq', 1, false);
SELECT pg_catalog.setval('public.auth_permission_id_seq', 288, true);
SELECT pg_catalog.setval('public.backups_backupjob_id_seq', 1, false);
SELECT pg_catalog.setval('public.backups_backuprecord_id_seq', 1, false);
SELECT pg_catalog.setval('public.backups_backupstate_id_seq', 1, false);
SELECT pg_catalog.setval('public.comments_blockedcount_id_seq', 1, false);
SELECT pg_catalog.setval('public.comments_visitor_id_seq', 1, false);
SELECT pg_catalog.setval('public.django_content_type_id_seq', 72, true);
SELECT pg_catalog.setval('public.django_migrations_id_seq', 93, true);
SELECT pg_catalog.setval('public.documents_articlepublicationaudit_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_articleviewdaily_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_document_tags_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_documentactivity_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_documenttrashaudit_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_documentview_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_favorite_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_versionimage_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_versionlink_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_versionrestoreaudit_id_seq', 1, false);
SELECT pg_catalog.setval('public.documents_versionvideo_id_seq', 1, false);
SELECT pg_catalog.setval('public.faces_face_id_seq', 1, false);
SELECT pg_catalog.setval('public.faces_facechange_id_seq', 1, false);
SELECT pg_catalog.setval('public.faces_facejob_id_seq', 1, false);
SELECT pg_catalog.setval('public.faces_facerejection_id_seq', 1, false);
SELECT pg_catalog.setval('public.faces_person_id_seq', 1, false);
SELECT pg_catalog.setval('public.linkbooks_linkconnection_books_id_seq', 1, false);
SELECT pg_catalog.setval('public.linkbooks_linkpreviousurl_id_seq', 1, false);
SELECT pg_catalog.setval('public.messaging_alertstate_id_seq', 1, false);
SELECT pg_catalog.setval('public.messaging_linkcode_id_seq', 1, false);
SELECT pg_catalog.setval('public.messaging_outbox_id_seq', 1, false);
SELECT pg_catalog.setval('public.messaging_pendingphoto_id_seq', 1, false);
SELECT pg_catalog.setval('public.messaging_telegramlink_id_seq', 1, false);
SELECT pg_catalog.setval('public.mfa_authenticator_id_seq', 1, false);
SELECT pg_catalog.setval('public.socialaccount_socialaccount_id_seq', 1, false);
SELECT pg_catalog.setval('public.socialaccount_socialapp_id_seq', 1, false);
SELECT pg_catalog.setval('public.socialaccount_socialtoken_id_seq', 1, false);
SELECT pg_catalog.setval('public.users_auditlog_id_seq', 1, false);
SELECT pg_catalog.setval('public.users_setupstate_id_seq', 1, false);
SELECT pg_catalog.setval('public.users_user_groups_id_seq', 1, false);
SELECT pg_catalog.setval('public.users_user_user_permissions_id_seq', 1, false);
