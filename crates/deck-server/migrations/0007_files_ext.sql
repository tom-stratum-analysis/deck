-- 0007_files_ext.sql — display names on files + the message<->file link.
--
-- `name` is display metadata ONLY (sanitized at upload in files_api): the
-- on-disk path is derived from sha256 alone, so this column can never steer
-- a filesystem path.
ALTER TABLE files ADD COLUMN name TEXT NOT NULL DEFAULT 'file';

-- Attachment link: a message references uploaded files in display order
-- (position 0..n). Both sides CASCADE so deleting a file or a message
-- never orphans the link row.
CREATE TABLE message_files (
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    file_id    UUID NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    position   SMALLINT NOT NULL DEFAULT 0,
    PRIMARY KEY (message_id, file_id)
);

-- Count/lookup of the messages a file is attached to (per-channel Files view, C5+).
CREATE INDEX message_files_file_idx ON message_files (file_id);
