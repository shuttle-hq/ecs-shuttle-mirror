## Shuttle Project Setup

To be able to load test the platform and proxy, we'll need to start some projects that we can target
in our tests. We can use image deployments to speed up the process, as we'll then skip the build
step.

### Create Projects

There are two ways to create projects with this script, either using a pre-built image, or doing a
standard deploy that uses codebuild to build the image for each deploy. The former takes about 30s
per deploy, whereas the codebuild deployment takes more than 6 minutes. If you want to build using
codebuild, simply run the script after modifying the relevant variables, listed below, and choose
option 2.

Modify the variables at the top of the script [here](setup_projects.sh)

- Set the API URL to the URL of the environment you want to create projects in.
- Adjust the sequence range as needed.

The script will will use a local version of cargo-shuttle, so you need to pass in the path to your
local shuttle repo to the script. See example below.

```bash
./setup_projects.sh ../../shuttle
```

If you'd like to deploy using an image URI, you need to first create the image. First, deploy an
image like you normally would:

<!-- TODO: add this initial deploy to the script. -->
```bash
# In the shuttle repository, run:
cargo run --bin shuttle -- \
    --wd examples/axum/hello-world \
    --api-url https://api.dev.shuttle.dev --name proxy-smoke-test \
    deploy --ad
```

Then, go the the ECR repo for projects in the environment you deployed to, and find the
entry that matches the ID of the project you just deployed. Copy the URI for that entry.

- Add the ECR URI from step 1 to the script variables [here](setup_projects.sh).

You're now ready to run the script to deploy projects with pre-built images. Run the script with the
shuttle repo path like above, and select option 1.

The script will create the projects, then parse the deployment URLs from the project creation
output. It will then write the URLs to a JSON file as an array, which the k6 scripts then use to
send requests to all the projects in the list.

> The script can
be expanded to also check the deployment status of each, but for now the easiest thing to do is to
go to the AWS ECS console and check if all the projects are running there.

### Clean Up

When you are done with your load testing, run the script again, but select the option to delete
projects. Note that the variables should be the same as the creation run to delete everything. If
you've ran the creation step several times with different ranges, make sure you do the same for the
deletion step, or make sure the sequence range covers all the projects you have created. You can do
a `project list` to verify if needed.

### Creating or Deleting in parallel

The easiest way to run the script in parallel is to start several terminals, and then passing
different sequences in the different terminals, e.g. `SEQUENCE_START=1 SEQUENCE_END=100` in one, and
`SEQUENCE_START=100 SEQUENCE_END=200` in another.

To delete all the created projects, simply run the delete using the same terminals, and the same
sequences. Or fewer terminals, but make sure to cover the full sequence range. 
