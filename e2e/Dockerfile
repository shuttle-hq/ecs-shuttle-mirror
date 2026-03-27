# Set the project name here so it is available for both stages, it is important that the generated
# project has the same package name as the project name we pass to the e2e-canary lambda.
#
# IMPORTANT: changing this name can affect our business analytics, as this name is used to filter
# out data from the canary project deployments.
ARG CANARY_PROJECT_NAME="e2e-canary-project"

FROM ghcr.io/cargo-lambda/cargo-lambda AS builder
WORKDIR /usr/app
ARG LAYER_URL
ENV LAYER_URL=$LAYER_URL
RUN mkdir -p /usr/app/extensions \
    && curl -Lo /usr/app/extensions/secrets-manager-extension.zip "$LAYER_URL" \
    && unzip /usr/app/extensions/secrets-manager-extension.zip -d /usr/app/extensions/secrets-manager-extension
COPY . .
# Install the Shuttle CLI so we can initiate an axum hello-world project for the e2e-canary, and zip
# it so it is ready for upload.
RUN /usr/app/install-shuttle.sh
ARG CANARY_PROJECT_NAME
RUN shuttle init --template axum --name $CANARY_PROJECT_NAME $CANARY_PROJECT_NAME --offline --api-key offline
RUN apt-get update && apt-get install -y zip && rm -rf /var/lib/apt/lists/*
RUN cd $CANARY_PROJECT_NAME && zip -r $CANARY_PROJECT_NAME.zip ./* -x "*.git*" -x "*/.git/*"

RUN cargo lambda build --bin lambda-canary --release --target x86_64-unknown-linux-gnu

FROM public.ecr.aws/lambda/provided:al2023.2024.07.10.10
ARG CANARY_PROJECT_NAME
ENV CANARY_PROJECT_NAME=$CANARY_PROJECT_NAME
ENV PROJECT_ARCHIVE_PATH=/var/$CANARY_PROJECT_NAME.zip
WORKDIR ${LAMBDA_TASK_ROOT}
COPY --from=builder /usr/app/target/lambda/lambda-canary/bootstrap /var/runtime/bootstrap
COPY --from=builder /usr/app/extensions/secrets-manager-extension /opt
COPY --from=builder /usr/app/$CANARY_PROJECT_NAME/$CANARY_PROJECT_NAME.zip /var

CMD ["./var/runtime/bootstrap"]
