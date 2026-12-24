-- The SecretStore's versioned secret entries (#656, design #634 section 8.2): one row for each
-- version of an entry, such as a GitHub link's refresh token. A write adds a version and never
-- changes or deletes one; a read gives the entry's newest version, the greatest `version`. A
-- version is a UUIDv7 minted by the plane, so versions sort by the time they were written.
--
-- `ciphertext` is the value encrypted with XChaCha20-Poly1305 under the store's key, with `nonce`
-- its random 24-byte nonce and the entry's name and version as associated data, so a row copied
-- under another name or version does not decrypt. The table never holds a value in plaintext, and
-- never the key.
CREATE TABLE secret_versions (
    name       text        NOT NULL,
    version    uuid        NOT NULL,
    nonce      bytea       NOT NULL CHECK (octet_length(nonce) = 24),
    ciphertext bytea       NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (name, version)
);
