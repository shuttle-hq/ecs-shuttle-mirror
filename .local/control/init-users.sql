INSERT INTO users (account_name, key, account_tier, user_id)
VALUES ('admin', 'SHU77L3ADMIN0000', 'admin', 'user_000000000000000000000ADMIN'),
       ('pro_user', 'SHU77L3PRO000000', 'pro', 'user_00000000000000000000000PRO'),
       ('free_user', 'SHU77L3FREE00000', 'basic', 'user_0000000000000000000000FREE'),
       ('growth_user', 'SHU77L3GROWTH000', 'growth', 'user_00000000000000000000GROWTH')
ON CONFLICT (user_id) DO UPDATE SET
    account_name = EXCLUDED.account_name,
    key          = EXCLUDED.key,
    account_tier = EXCLUDED.account_tier,
    user_id      = EXCLUDED.user_id;
