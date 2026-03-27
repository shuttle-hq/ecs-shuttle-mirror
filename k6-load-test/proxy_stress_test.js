import http from 'k6/http';

export const options = {
  // TODO: tweak thresholds.
  thresholds: {
    http_req_failed: [{ threshold: 'rate<0.01', abortOnFail: true }], // fail if 1% of requests fail
    http_req_duration: ['p(99)<1000'], // fail if p99 duration is greater than 1000ms
  },
  // Key configurations for Stress in this section
  stages: [
    { duration: '30s', target: 100 }, // traffic ramp-up to 100 users over 30 seconds
    { duration: '30m', target: 100 }, // stay at 100 users for 30 minutes
    { duration: '20s', target: 0 }, // ramp-down to 0 users
  ],
};

// TODO: use sharedarray or https://grafana.com/docs/k6/latest/javascript-api/k6-experimental/fs/
const projects = JSON.parse(open('./project_urls.json'));

export default function () {
  http.batch(projects);
}
