#!/bin/bash

# Variables
# The API url for the environment we want to create projects in.
API_URL="https://api.dev.shuttle.dev"
# The image to use for deployments.
IMAGE_URI="111122223333.dkr.ecr.eu-west-2.amazonaws.com/proj_01j5dft50710yc8p9693sxkn3x:bld_01J5N6H580H15V7HSWCJF0P52H"
# The sequence number is used as the project name, increase the range to create more projects.
SEQUENCE_START="${SEQUENCE_START:-1}"
SEQUENCE_END="${SEQUENCE_END:-10}"

# Where the project creation output is piped to.
OUTPUT_FILE="output.txt"
# Where the parsed project URLs are piped to.
JSON_OUTPUT_FILE="project_urls.json"

# Check if the shuttle repository path is provided as an argument
if [ -z "$1" ]; then
    echo "Error: You must provide the path to the local shuttle repository."
    exit 1
fi

SHUTTLE_REPO="$1"
MANIFEST_PATH="$SHUTTLE_REPO/Cargo.toml"
WORKING_DIRECTORY="$SHUTTLE_REPO/examples/axum/hello-world"

# Check if the manifest file exists
if [ ! -f "$MANIFEST_PATH" ]; then
    echo "Error: Cargo.toml file not found at the provided path: $MANIFEST_PATH"
    exit 1
fi

# Function to deploy projects and extract URLs
deploy_projects() {
    local use_image="$1"
    echo "Deploying projects..."
    for i in $(seq $SEQUENCE_START $SEQUENCE_END); do
        if [ "$use_image" = true ]; then
            cargo run --manifest-path "$MANIFEST_PATH" --bin shuttle -- \
                --api-url "$API_URL" \
                --name $i \
                deploy --image "$IMAGE_URI" --nf >> "$OUTPUT_FILE" 2>> error.log
        else
            cargo run --manifest-path "$MANIFEST_PATH" --bin shuttle -- \
                --api-url "$API_URL" --wd "$WORKING_DIRECTORY" \
                --name $i \
                deploy --nf >> "$OUTPUT_FILE" 2>> error.log
        fi

        if [ $? -ne 0 ]; then
            echo "Error deploying project $i. Check error.log for details."
            continue
        fi
    done

    echo "Extracting deployment URLs and creating JSON file..."
    urls=()
    while IFS= read -r line; do
        if [[ $line =~ https://[a-zA-Z0-9.-]+\.shuttle\.app ]]; then
            urls+=("\"${BASH_REMATCH[0]}\"")
        fi
    done < "$OUTPUT_FILE"

    json_array=$(IFS=, ; echo "[${urls[*]}]")
    echo "$json_array" > "$JSON_OUTPUT_FILE"
    echo "Deployment URLs saved to $JSON_OUTPUT_FILE"
}

# Function to clean up projects
cleanup_projects() {
    echo "Cleaning up deployed projects..."
    for i in $(seq $SEQUENCE_START $SEQUENCE_END); do
        cargo run --manifest-path "$MANIFEST_PATH" --bin shuttle -- \
            --api-url "$API_URL" --wd "$WORKING_DIRECTORY" \
            --name $i \
            project delete -y >> error.log 2>&1

        if [ $? -ne 0 ]; then
            echo "Error cleaning up project $i. Check error.log for details."
            continue
        fi
    done
    echo "All projects cleaned up."

    # Clear the project URLs file
    > "$JSON_OUTPUT_FILE"
    echo "Cleared the project URLs file: $JSON_OUTPUT_FILE"
}

# Main script logic
echo "What would you like to do?"
echo "1. Deploy projects with pre-built image and extract URLs"
echo "2. Deploy projects with codebuild and extract URLs"
echo "3. Delete deployed projects"
read -p "Enter your choice (1, 2, or 3): " choice

case $choice in
    1)
        deploy_projects true
        ;;
    2)
        deploy_projects false
        ;;
    3)
        cleanup_projects
        ;;
    *)
        echo "Invalid choice. Please run the script again and select 1, 2, or 3."
        ;;
esac
