-- Rails `store ... coder: JSON` saves messages.content_attributes and external_source_ids as JSON strings
-- ("{\"in_reply_to\":1}"). Pulsar reads and merges them as objects, so replies, delivery errors and flags
-- on migrated messages were invisible and merges turned into arrays. Unwrap them once; the column comment
-- marks a converted database so later starts skip the table scan.
DO $$
BEGIN
  IF to_regclass('messages') IS NULL
     OR col_description('messages'::regclass, (SELECT attnum FROM pg_attribute
          WHERE attrelid = 'messages'::regclass AND attname = 'content_attributes')) = 'pulsar:json-object' THEN
    RETURN;
  END IF;
  UPDATE messages SET content_attributes = COALESCE(NULLIF(content_attributes #>> '{}', ''), '{}')::json
   WHERE json_typeof(content_attributes) = 'string';
  UPDATE messages SET external_source_ids = COALESCE(NULLIF(external_source_ids #>> '{}', ''), '{}')::jsonb
   WHERE jsonb_typeof(external_source_ids) = 'string';
  COMMENT ON COLUMN messages.content_attributes IS 'pulsar:json-object';
END $$;
