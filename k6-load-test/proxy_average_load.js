import http from 'k6/http';

export const options = {
  thresholds: {
    http_req_failed: [{ threshold: 'rate<0.01', abortOnFail: true }], // fail if 1% of requests fail
    http_req_duration: ['p(99)<1000'], // fail if p99 duration is greater than 1000ms
  },
  stages: [
    { duration: '5m', target: 100 }, // traffic ramp-up from 1 to 100 users over 5 minutes.
    { duration: '5m', target: 100 }, // stay at 100 users for 5 minutes
    { duration: '1m', target: 0 }, // ramp-down to 0 users
  ],
};

// TODO: use sharedarray or https://grafana.com/docs/k6/latest/javascript-api/k6-experimental/fs/
const projects = JSON.parse(open('./project_urls.json'));
export default function () {
  http.batch(projects);
  // See https://github.com/grafana/k6-learn/blob/main/Modules/II-k6-Foundations/05-Adding-think-time-using-sleep.md
  //   sleep(1);
}
