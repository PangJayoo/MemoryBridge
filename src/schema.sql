PRAGMA foreign_keys=ON;
PRAGMA secure_delete=ON;
PRAGMA trusted_schema=OFF;
PRAGMA synchronous=NORMAL;
PRAGMA temp_store=MEMORY;
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS sources(
  project TEXT NOT NULL, source TEXT NOT NULL, agent TEXT NOT NULL,
  signature TEXT NOT NULL, audience INTEGER NOT NULL,
  digest TEXT NOT NULL, healthy INTEGER NOT NULL, skipped INTEGER NOT NULL,
  checked INTEGER NOT NULL, PRIMARY KEY(project,source)
) STRICT;
CREATE TABLE IF NOT EXISTS facts(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL,
  fingerprint TEXT NOT NULL, body TEXT NOT NULL, topic TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 1, changed INTEGER NOT NULL, retired INTEGER NOT NULL DEFAULT 0,
  UNIQUE(project,fingerprint)
) STRICT;
CREATE INDEX IF NOT EXISTS topics ON facts(project,topic);
-- A translated topic changes fact identity. Keep a content-only hash for
-- recognizing copies, including ones that arrive after the original retires.
CREATE TABLE IF NOT EXISTS body_keys(
  fact INTEGER PRIMARY KEY REFERENCES facts, digest TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS body_digest ON body_keys(digest);
CREATE TABLE IF NOT EXISTS origins(
  id INTEGER PRIMARY KEY, project TEXT NOT NULL, source TEXT NOT NULL,
  record TEXT NOT NULL, generation INTEGER NOT NULL, fact INTEGER NOT NULL REFERENCES facts,
  role TEXT NOT NULL, parent INTEGER, active INTEGER NOT NULL,
  expires INTEGER, signature TEXT NOT NULL,
  UNIQUE(project,source,record)
) STRICT;
CREATE INDEX IF NOT EXISTS origins_fact ON origins(fact,active,role);
CREATE INDEX IF NOT EXISTS origins_parent ON origins(parent);
CREATE TABLE IF NOT EXISTS sections(
  origin INTEGER PRIMARY KEY REFERENCES origins, family TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('preference','knowledge','caution'))
) STRICT;
CREATE INDEX IF NOT EXISTS sections_family ON sections(family);
CREATE TABLE IF NOT EXISTS quoted_prompts(
  digest TEXT NOT NULL, origin INTEGER NOT NULL REFERENCES origins,
  PRIMARY KEY(digest,origin)
) STRICT;
CREATE INDEX IF NOT EXISTS by_question_origin ON quoted_prompts(origin);
CREATE TRIGGER IF NOT EXISTS drop_quoted_prompt AFTER UPDATE OF active,fact ON origins
BEGIN
  DELETE FROM quoted_prompts WHERE origin=old.id;
END;
CREATE TABLE IF NOT EXISTS components(
  fact INTEGER NOT NULL REFERENCES facts, digest TEXT NOT NULL, PRIMARY KEY(fact,digest)
) STRICT;
CREATE INDEX IF NOT EXISTS components_digest ON components(digest);
CREATE TABLE IF NOT EXISTS file_cache(
  project TEXT NOT NULL, source TEXT NOT NULL, doc TEXT NOT NULL,
  digest TEXT NOT NULL, skipped INTEGER NOT NULL,
  PRIMARY KEY(project,source,doc)
) STRICT;
CREATE TABLE IF NOT EXISTS membership(
  project TEXT NOT NULL, source TEXT NOT NULL, doc TEXT NOT NULL, record TEXT NOT NULL,
  PRIMARY KEY(project,source,doc,record)
) STRICT;
CREATE TABLE IF NOT EXISTS reconsider(fact INTEGER PRIMARY KEY) STRICT;
CREATE TRIGGER IF NOT EXISTS changed_witness AFTER UPDATE OF active, fact, role ON origins
BEGIN
  INSERT OR IGNORE INTO reconsider VALUES(old.fact);
END;
CREATE TRIGGER IF NOT EXISTS echo_witness AFTER INSERT ON origins WHEN new.role='echo'
BEGIN
  INSERT OR IGNORE INTO reconsider VALUES(new.fact);
END;
CREATE TRIGGER IF NOT EXISTS moved_echo AFTER UPDATE OF fact ON origins WHEN new.role='echo'
BEGIN
  INSERT OR IGNORE INTO reconsider VALUES(new.fact);
END;
CREATE VIRTUAL TABLE IF NOT EXISTS words USING fts5(body,labels,tokenize='unicode61 tokenchars ''_''');
-- Native token postings track the same FTS rows used by recall.
CREATE VIRTUAL TABLE IF NOT EXISTS vocabulary USING fts5vocab(words, instance);
CREATE TABLE IF NOT EXISTS provenance(
  origin INTEGER PRIMARY KEY REFERENCES origins ON DELETE CASCADE,
  scope TEXT NOT NULL, label TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS by_scope ON provenance(scope);
CREATE INDEX IF NOT EXISTS by_label ON provenance(label,scope);
CREATE TABLE IF NOT EXISTS lexemes(
  origin INTEGER NOT NULL REFERENCES origins ON DELETE CASCADE,
  word TEXT NOT NULL, category TEXT NOT NULL, PRIMARY KEY(origin,word)
) STRICT;
CREATE INDEX IF NOT EXISTS term_evidence ON lexemes(word,origin);
CREATE TABLE IF NOT EXISTS aliases(
  origin INTEGER NOT NULL REFERENCES origins ON DELETE CASCADE,
  term TEXT NOT NULL, expansion TEXT NOT NULL, kind TEXT NOT NULL, anchor TEXT NOT NULL,
  PRIMARY KEY(origin,term,expansion)
) STRICT;
CREATE INDEX IF NOT EXISTS lookup_term ON aliases(anchor,origin);
CREATE TRIGGER IF NOT EXISTS withdraw_terms AFTER UPDATE OF active,role,fact ON origins
BEGIN
  DELETE FROM aliases WHERE origin=old.id;
  DELETE FROM lexemes WHERE origin=old.id;
  DELETE FROM provenance WHERE origin=old.id AND new.active=0;
END;
CREATE TABLE IF NOT EXISTS changes(
  id INTEGER PRIMARY KEY, project TEXT NOT NULL, source TEXT NOT NULL, record TEXT NOT NULL,
  generation INTEGER NOT NULL, fact INTEGER NOT NULL, action TEXT NOT NULL, at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS changes_origin ON changes(project,source,record,generation);
CREATE INDEX IF NOT EXISTS changes_fact ON changes(fact);
CREATE TABLE IF NOT EXISTS forgotten(
  project TEXT NOT NULL, digest TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(project,digest)
) STRICT;
CREATE TABLE IF NOT EXISTS deliveries(
  project TEXT NOT NULL, agent TEXT NOT NULL, fact INTEGER NOT NULL, last_seen INTEGER NOT NULL,
  PRIMARY KEY(project,agent,fact)
) STRICT;
CREATE TABLE IF NOT EXISTS sessions(
  session TEXT PRIMARY KEY, used INTEGER NOT NULL, last_seen INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS exposures(
  session TEXT NOT NULL, fact INTEGER NOT NULL, version INTEGER NOT NULL, turn TEXT NOT NULL,
  PRIMARY KEY(session,fact,version)
) STRICT;
CREATE TABLE IF NOT EXISTS turns(
  session TEXT NOT NULL, turn TEXT NOT NULL, policy TEXT NOT NULL, prompt TEXT NOT NULL, refs TEXT NOT NULL,
  cost INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY(session,turn)
) STRICT;
CREATE TABLE IF NOT EXISTS handoffs(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL, branch TEXT NOT NULL,
  agent TEXT NOT NULL, session TEXT NOT NULL, body TEXT NOT NULL, expires INTEGER NOT NULL,
  UNIQUE(project,branch,session)
) STRICT;
CREATE TABLE IF NOT EXISTS counters(
  project TEXT NOT NULL, agent TEXT NOT NULL, reason TEXT NOT NULL, hits INTEGER NOT NULL, tokens INTEGER NOT NULL,
  PRIMARY KEY(project,agent,reason)
) STRICT;
CREATE VIEW IF NOT EXISTS live AS
 SELECT o.id AS oid,o.project,o.fact,o.source,s.agent,s.audience,f.body,f.topic,f.version
 FROM origins o JOIN sources s ON (o.project=s.project AND o.source=s.source)
 JOIN facts f ON f.id=o.fact
 WHERE o.active=1 AND s.healthy=1 AND f.retired=0 AND o.role='original'
 AND (o.expires IS NULL OR o.expires>unixepoch());
