INSERT INTO projects (id, user_id, name, secret, nonce)
VALUES (
    'proj_01JNG9NR5J5J0YBABJCZ2652P6',
    'user_000000000000000000000ADMIN',
    'shuttle-test',
    'SHU77L3ADMIN0000',
    'aaaa'
);
INSERT INTO project_config (project_id, raw_json)
VALUES (
    'proj_01JNG9NR5J5J0YBABJCZ2652P6',
    jsonb_build_object(
        'cluster_arn', 'arn:aws:ecs:eu-west-2:000000000000:cluster/local-user-cluster-fargate-1',
        'compute_tier', 'xs',
        'type', 'Pingora'
    )
);
