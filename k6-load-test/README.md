## K6 Load Tests

You will need the k6 CLI, or an IDE extension, to run these tests. See installation docs [here](https://grafana.com/docs/k6/latest/set-up/install-k6/).

- [K6 docs](https://grafana.com/docs/k6/latest/)

## Proxy Load Tests

### Smoke Test

- [K6 docs](https://grafana.com/docs/k6/latest/testing-guides/test-types/smoke-testing/) on smoke testing.

To do a simple smoke test, start a single project, using the setup projects scrip with a sequence
range of 1-2, then run the following command with the k6 CLI:

```bash
k6 run proxy_smoke_test.js
```

### Constant Rate

- [K6 docs](https://grafana.com/docs/k6/latest/testing-guides/test-types/smoke-testing/) on smoke testing.

To do a constant rate test, start as many projects as you'd like, using the setup projects script,
then run the following command with the k6 CLI. The test will try to produce the desired RPS, and it
will utilize as many VUs as it needs within the limit. We can also pre-allocate VUs.

Config:
- `RATE` - adjust the RPS, default 50.
- `DURATION` - adjust test duration, default 30s.
- `VU` - adjust the pre-allocated VUs, default 300.
- `MAX_VU` - adjust the max VUs, default 500.

```bash
# Example with all config set.
k6 run proxy_smoke_test.js -e RATE=100 -e DURATION=20s -e VU=150 -e MAX_VU=200
```


### Average-load Test

- [K6 docs](https://grafana.com/docs/k6/latest/testing-guides/test-types/load-testing/) on average-load testing.

To do an average load test, we will need to first start several projects, as we can't produce a
realistic load against a single project. To achieve this, refer to the
[Shuttle project setup guide](SETUP_PROJECTS.md).

```bash
k6 run proxy_average_load.js
```

### Stress Test

- [K6 docs](https://grafana.com/docs/k6/latest/testing-guides/test-types/stress-testing/) on stress testing.

To do a spike load test, we will need to first start several projects, as we can't produce a
realistic load against a single project. To achieve this, refer to the
[Shuttle project setup guide](SETUP_PROJECTS.md).

```bash
k6 run proxy_stress_test.js
```

### Spike Test

- [K6 docs](https://grafana.com/docs/k6/latest/testing-guides/test-types/spike-testing/) on spike.

To do a spike test, we will need to first start several projects, as we can't produce a
realistic load against a single project. To achieve this, refer to the
[Shuttle project setup guide](SETUP_PROJECTS.md).

```bash
k6 run proxy_spike_test.js
```

### Spike and Average
TODO: We should have a test that runs both a low-to-average load test at the same time as a spike,
and see how the low-to-average test is affected. We'd likely want to run two scripts for this, or
potentially use two different scenarios in the script options.

# TODOs
- Export test results to Datadog: https://docs.datadoghq.com/integrations/k6/
- Iterate on failure thresholds for each test.
- Deduplicate some init logic, re-use scripts across tests.
- We can also create functionality tests, e.g. a canary e2e test.
- Consider using RPS limits rather than just running each VU on max.
- Consider using more sleeps in tests.
- Decide which is better to send requests to many projects: random project or batch to all.
