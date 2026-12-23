//! Key proofs on disk: one per identity key in the KT log, beside it. Public material like the
//! log itself, so in the clear like it. A database without the table gets it when it is
//! opened; a relay that does not know the table leaves it alone.

use kt_log::KeyProof;
use rusqlite::params;

use super::Db;

impl Db {
    /// Keep these proofs, each in place of what the table had for its identity key, in one
    /// commit.
    pub fn put_key_proofs(&self, proofs: &[&KeyProof]) -> rusqlite::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut put = tx.prepare(
                "INSERT INTO key_proofs (identity_key, signing_key, proof) VALUES (?1, ?2, ?3)
                 ON CONFLICT(identity_key) DO UPDATE SET
                     signing_key = excluded.signing_key, proof = excluded.proof",
            )?;
            for p in proofs {
                put.execute(params![p.identity_key, p.signing_key, p.proof])?;
            }
        }
        tx.commit()
    }

    /// Every stored proof, unchecked: verify before use.
    pub fn load_key_proofs(&self) -> rusqlite::Result<Vec<KeyProof>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT identity_key, signing_key, proof FROM key_proofs")?;
        let rows = stmt.query_map([], |r| {
            Ok(KeyProof {
                identity_key: r.get(0)?,
                signing_key: r.get(1)?,
                proof: r.get(2)?,
            })
        })?;
        rows.collect()
    }
}
