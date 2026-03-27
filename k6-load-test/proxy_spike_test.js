import http from 'k6/http';

export const options = {
  thresholds: {
    http_req_failed: [{ threshold: 'rate<0.01', abortOnFail: true }], // fail if 1% of requests fail
    http_req_duration: ['p(99)<1000'], // fail if p99 duration is greater than 1000ms
  },
  // Key configurations for Stress in this section
  stages: [
    { duration: '10s', target: 150 },
    { duration: '1m', target: 150 },
    { duration: '20s', target: 0 },
  ],
};

// TODO: use sharedarray or https://grafana.com/docs/k6/latest/javascript-api/k6-experimental/fs/
const projects = JSON.parse(open('./project_urls.json'));

export default function () {
  http.batch(projects);
}
