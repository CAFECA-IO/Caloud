// Info: (20270101 - Luphia) FR-ENV-06 Minimal read-only adapter for isolated copies.
// No transaction or MDBX memory address crosses the copy boundary.
#include <mdbx.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

struct snapshot {
    MDBX_env *env;
    MDBX_txn *txn;
};

void checkpoint_close(struct snapshot *db) {
    if (!db) return;
    if (db->txn) (void)mdbx_txn_abort(db->txn);
    if (db->env) (void)mdbx_env_close(db->env);
    free(db);
}

struct snapshot *checkpoint_open(const char *directory) {
    struct snapshot *db = calloc(1, sizeof(*db));
    if (!db) return NULL;
    const MDBX_env_flags_t flags = MDBX_RDONLY | MDBX_EXCLUSIVE | MDBX_VALIDATION;
    if (mdbx_env_create(&db->env) != MDBX_SUCCESS ||
        mdbx_env_set_maxdbs(db->env, 64) != MDBX_SUCCESS ||
        mdbx_env_open(db->env, directory, flags, 0600) != MDBX_SUCCESS ||
        mdbx_txn_begin(db->env, NULL, MDBX_TXN_RDONLY, &db->txn) != MDBX_SUCCESS) {
        checkpoint_close(db);
        return NULL;
    }
    return db;
}

int checkpoint_read(struct snapshot *db, const char *table, void *input, size_t len,
                    unsigned char *out, size_t space) {
    MDBX_dbi id;
    MDBX_val key = {.iov_base = input, .iov_len = len}, value = {0};
    if (!db || !table || !input || !out || !len || len > 64 || space > (1 << 20) ||
        mdbx_dbi_open(db->txn, table, MDBX_DB_DEFAULTS, &id) != MDBX_SUCCESS) return -1;
    int rc = mdbx_get(db->txn, id, &key, &value);
    if (rc == MDBX_NOTFOUND) return 0;
    if (rc != MDBX_SUCCESS || !value.iov_len || value.iov_len > space) return -1;
    memcpy(out, value.iov_base, value.iov_len);
    return (int)value.iov_len;
}
