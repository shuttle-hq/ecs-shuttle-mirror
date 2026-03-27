import http from 'k6/http';
import { sleep } from 'k6';

export const options = {
  thresholds: {
    http_req_failed: [{ threshold: 'rate<0.01', abortOnFail: true }], // fail if 1% of requests fail
    http_req_duration: ['p(99)<1000'], // fail if p99 duration is greater than 1000ms
  },
  // A number specifying the number of VUs to run concurrently.
  vus: 5,
  // A string specifying the total duration of the test run.
  duration: '30s',
};

// The function that defines VU logic.
//
// See https://grafana.com/docs/k6/latest/examples/get-started-with-k6/ to learn more
// about authoring k6 scripts.

// TODO: use sharedarray or https://grafana.com/docs/k6/latest/javascript-api/k6-experimental/fs/
const projects = JSON.parse(open('./project_urls.json'));
export default function () {
  http.batch(projects);
  // See https://github.com/grafana/k6-learn/blob/main/Modules/II-k6-Foundations/05-Adding-think-time-using-sleep.md
  sleep(1);
}
