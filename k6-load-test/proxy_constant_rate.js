import http from 'k6/http';

export const options = {
  scenarios: {
    constant_request_rate: {
      executor: 'constant-arrival-rate',
      rate: __ENV.RATE ? __ENV.RATE : 50,
      timeUnit: '1s', // 50 iterations per second, i.e. 50 RPS
      duration: __ENV.DURATION ? __ENV.DURATION : '30s',
      preAllocatedVUs: __ENV.VU ? __ENV.VU : 300, // how large the initial pool of VUs would be
      maxVUs: __ENV.MAX_VU ? __ENV.MAX_VU : 500, // if the preAllocatedVUs are not enough, we can initialize more
    },
  },
};

const projects = JSON.parse(open('./project_urls.json'));
export default function () {
  http.batch(projects);
}
