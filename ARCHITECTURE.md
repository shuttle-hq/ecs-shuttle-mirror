## Shuttle Project Deployment Flow

```mermaid
sequenceDiagram
    box rgba(70, 130, 180, 0.04) Shuttle User
    participant Client
    end
    box rgba(70, 130, 180, 0.04) Control Service
    participant API
    participant RDS
    participant S3
    participant CodeBuild
    participant CloudMap
    participant ECS
    participant DeploymentTask
    end
    box rgba(70, 130, 180, 0.04) Proxy Service
    participant Proxy
    participant DynamoDB
    end

    Client->>+API: Create project  
    API->>+RDS: Insert metadata in projects table
    API-->>-Client: Return project response
    Client->>+API: Deploy (upload archive)
    API->>+S3: Upload project zip archive
    S3-->>-API: Return S3 object identifier
    API-->>-Client: Return S3 object identifier

    Client->>+API: Deploy (create deployment)
    API->>+RDS: Insert metadata in deployments table
    API->>+RDS: Insert metadata in builds table
    API->>+CodeBuild: Create CodeBuild project, start build
    API->>+DeploymentTask: Start deployment background task
    API-->>-Client: Build started


    Note over API, DeploymentTask: Background worker polls CodeBuild status and updates build table


    DeploymentTask->>+RDS: Poll build status until end state or timeout
    RDS-->>-DeploymentTask: Build succeeded

    DeploymentTask->>+ECS: describe_services
    ECS-->>-DeploymentTask: Return active services count
    DeploymentTask->>RDS: Insert secrets into resources table
    DeploymentTask->>+CloudMap: Create cloudmap service (if it doesn't exist)
    CloudMap-->>-DeploymentTask: Return cloudmap service ID
    DeploymentTask->>RDS: Insert cloudmap service ID into projects table
    DeploymentTask->>+CloudMap: Get service discovery namespace by ID
    CloudMap-->>-DeploymentTask: Return service discovery namespace
    DeploymentTask->>Proxy: Send project data and namespace ID to Proxy
    Proxy->>DynamoDB: Insert project fqdn and certificate
    DeploymentTask->>+ECS: List task definitions for project
    ECS-->-DeploymentTask: Return task definitions
    DeploymentTask->>+ECS: List tasks for project
    ECS-->-DeploymentTask: Return tasks
    DeploymentTask->>+ECS: Register project task definition
    ECS-->-DeploymentTask: Return task definition
    DeploymentTask->>ECS: Create ECS service (update if it already exists)
    DeploymentTask->>ECS: Deregister old task definitions
    DeploymentTask->>RDS: Update ECS deployment id in deployments table

    Note over API, DeploymentTask: The ecs-events Lambda listens to ECS events and updates the deployment state

    Note over Client, API: Repeat until deployment reaches end state
    Client->>+API: Poll deployment status
    API->>+RDS: Fetch deployment status
    RDS-->>-API: Return deployment status
    API-->>-Client: Return deployment status
```

### Missing Pieces

- After the deployment reaches the running state, which is also returned to the user, the runtime
will start provisioning the resources the user requested with IFC. For most cases this will be
quick, but for RDS and potential future resources it can take a long time. We need to change this so
the deployment does not appear ready for usage before it is finished provisioning resources.
- After the deployment, our user's users will be able to reach their application through the proxy
(if the application is an HTTP server). This is not yet included in the diagram.
- The path of deploying a pre-built image from an ECR repository is not included, as it's not
available to the public. But it is largely the same, except for it skipping the CodeBuild steps.
- The ECS events lambda continuously listens for ecs events and then interacts with the control
API, which interacts with RDS. We could illustrate that better than just a note in the diagram.
- The CodeBuildStatusWorker continuously interacts with the CodeBuild API and RDS, we could 
illustrate that better than just a note as well.
