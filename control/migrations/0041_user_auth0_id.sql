-- auth0_id is made nullable since some users (admins, www) are not linked to an auth0 user
ALTER TABLE users ADD COLUMN auth0_id TEXT;

UPDATE users SET auth0_id = account_name
WHERE
    account_name LIKE 'github-%'
    OR account_name LIKE 'google-oauth2-%'
    OR account_name LIKE 'auth0-%'
;
UPDATE users SET auth0_id = replace(auth0_id, 'github-', 'github|');
UPDATE users SET auth0_id = replace(auth0_id, 'google-oauth2-', 'google-oauth2|');
UPDATE users SET auth0_id = replace(auth0_id, 'auth0-', 'auth0|');
