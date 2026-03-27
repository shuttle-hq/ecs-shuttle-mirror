# ECS Event Handling In `shuttle-control`

## Contents

- [Definitions](#quick--dirty-definition-of-terms)
    - [Task Definition](#task-definition)
    - [Task](#task)
    - [Service](#service)
    - [The Important Part](#the-important-part)
- [ECS Events](#ecs-events)
    - Why `Task State Change` Events Need Special Handling
        - [Short Explanation](#short-explanation)
        - [Long Explanation](#long-explanation)

## Quick & Dirty Definition Of Terms

### Task Definition

An ECS [Task Definition](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/task_definitions.html) is a
collection of one or more container configurations. It is functionally equivalent to a
Kubernetes [Pod](https://kubernetes.io/docs/reference/kubernetes-api/workload-resources/pod-v1/), or a single element in
the top-level [`services`](https://docs.docker.com/reference/compose-file/services/) array of a Docker Compose file.
It specifies everything that ECS needs to know in order to correctly run a given workload.

### Task

An ECS [Task](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/standalone-task-create.html) is created when
a [Task Definition](#task-definition) is run directly, which launches the container(s) defined in the task definition
and simply lets them run until they are explicitly stopped via user action (console or CLI), or exit on their own. It is
functionally equivalent to a
Kubernetes [Job](https://kubernetes.io/docs/reference/kubernetes-api/workload-resources/job-v1/) / [CronJob](https://kubernetes.io/docs/reference/kubernetes-api/workload-resources/cron-job-v1/),
or a simple `docker run -d --rm ...` command. The AWS docs intimate that "bare" / direct-run `Tasks` are the ECS answer
for shorter-running, fire-and-forget style jobs that don't necessarily need lifecycle management.

### Service

A [Service](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_services.html) is used to guarantee that a
given workload will always have some (configurable) number of [Tasks](#task) running at all times. They are functionally
equivalent to a
Kubernetes [Deployment](https://kubernetes.io/docs/reference/kubernetes-api/workload-resources/deployment-v1/),
or a single element *with a populated [`deploy`](https://docs.docker.com/reference/compose-file/deploy/) field* in
the top-level [`services`](https://docs.docker.com/reference/compose-file/services/) array of a Docker Compose file.
When controlled by a `Service`, if one or more of a task's container(s) exits due to an error, the ECS `Service` will
start a new `Task` from the same [`Task Definition`](#task-definition) and replace the failed `Task` with a new one
if/when it becomes "healthy".

### The Important Part

The definitions above are (objectively) fascinating, and *obviously* self-explanatory. We ran it by a panel of experts,
and they unanimously agreed. **However**, on the off chance this is you right now:

![what does it mean](img/what-does-it-mean.gif)

> [!IMPORTANT]
> The important points are:
> - [`Service`](#service) configurations *reference* [`Task Definitions`](#task-definition)
> - `Services` are responsible for creating [`Tasks`](#task), and for replacing them if/when they fail
> - `Services` do not *control* nor can they *change* `Task Definitions`, and the same is true in reverse

## ECS Events

Per the AWS [docs](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_cwe_events.html):

> Amazon ECS tracks the state of each of your tasks and services. If the state of a task or service changes,
> an event is generated and is sent to Amazon EventBridge. `blah blah blah` ... In some cases, multiple events
> are generated for the same activity. `blah blah blah` ... task state change events contain two version fields:
> - The `version` field in the main body of the event is set to 0 on all events
> - The `version` field in the `detail` object of the event describes the version of the associated resource.
    > **_Each time a resource changes state, this version is incremented_** (emphasis not present in actual AWS docs).

That's *basically* all the AWS docs have to say on the subject, which **really** buries the lede on several important
facts. Here's the missing (critically important) parts:

- ECS-emitted events are *guaranteed* to be delivered to EventBridge *at least* once
    - implication: in this particular instance, the durable delivery guarantee between ECS and EventBridge is at least
      partially responsible for why events may be delivered out of order or more than once as event delivery will be
      continuously retried until it succeeds *at least once*
    - references:
        - [Explicitly stated](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_cwet_handling.html#:~:text=events%20on%20an-,at%20least%20once,-basis.%20This%20means)
        - [Event Delivery From AWS Services](https://docs.aws.amazon.com/eventbridge/latest/userguide/eb-service-event.html#:~:text=Amazon%20Elastic%20Container%20Service)
        - [`Durable` vs.
          `Best Effort` Delivery](https://docs.aws.amazon.com/eventbridge/latest/userguide/eb-service-event-delivery-level.html#:~:text=not%20be%20delivered.-,Durable%20delivery,-means%20the%20service)
- ECS [Task State Change](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_task_events.html) events are
  emitted with respect to each **task instance**, with the value of `detail.version` being monotonically incremented by
  one for every event emitted *for a given task* **_instance_**
    - implication: from `control`'s perspective, task state change events cannot *actually* be correctly ordered using
      *only* the value of `detail.version` (see [here](#why-ordering-task-state-change-events-needs-special-handling)
      for details of why this is the case)
    - references:
        - [Event Handling Example Code](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_cwet_handling.html#ecs_cwet_handling_example)
            - this isn't a straightforward reference, but reading through the two code examples makes it clear that
              events are emitted (effectively) as a "set" for a task, not for a task definition, or service
        - [Task State Change Event Causes](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/ecs_task_events.html#:~:text=The-,following%20scenarios,-cause%20task%20state)

### Why Ordering `Task State Change` Events Needs Special Handling

#### Short Explanation

Because `control` (currently) uses a one-to-one mapping model between [`ECS Tasks`](#task) and `Projects`, which
*effectively* matches... reality right up until it doesn't.

#### Long Explanation

ECS's "unit of work" is (effectively) `Tasks`, whereas `control`'s "unit of work" is (currently)
`Projects`[¹](#shuttle-projects). Currently, `control` operates on a one-project-one-[service](#service) model.
The `Services` that `control` (again, currently) creates define exactly two containers:

- `runtime` = compiled user code
- `sidecar` = [shuttle-sidecar](../../sidecar/README.md)

## Notes

- <span id="shuttle-projects">1</a>: Technically, this is dependent on perspective. Arguably, `control`'s
  "unit of work" is `Deployments`, but "deployment" means two slightly different things to ECS and `control`.
  In the future, if/when Shuttle adds support for things like auto-scaling or workspace-as-a-project deployments
  it might change, but it is (currently) equally accurate to say that it's `Projects` and just avoid the potential
  confusion altogether.

