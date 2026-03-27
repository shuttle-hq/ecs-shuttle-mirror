#!/bin/bash

# The script requires a csv file with a list of projects to stop, and also accepts an optional arg
# for sleep duration.
# The script expects the first column of the csv file to hold the project id.

if [ "$#" -lt 1 ]; then
    echo "Usage: $0 <csv_file> [sleep_duration=5]"
    exit 1
fi

csv_file="$1"
sleep_duration="${2:-5}"

# Validate file existence
if [ ! -f "$csv_file" ]; then
    echo "Error: File '$csv_file' not found."
    exit 1
fi

# Validate sleep duration
if ! [[ "$sleep_duration" =~ ^[0-9]+$ ]] || [ "$sleep_duration" -lt 0 ]; then
    echo "Error: sleep_duration must be a non-negative integer."
    exit 1
fi

# Set CSV row counter (starting from 2 since we skip header)
csv_row=2

# Skip header and iterate over CSV lines
tail -n +2 "$csv_file" | while IFS=',' read -r project_id _; do
    # Strip surrounding quotes
    project_id=$(echo "$project_id" | sed 's/^"\(.*\)"$/\1/')

    # Skip empty or invalid entries
    if [ -z "$project_id" ]; then
        csv_row=$((csv_row + 1))
        continue
    fi

    echo "[Row $csv_row] Stopping project: $project_id"
    SHUTTLE_ADMIN=true shuttle deployment stop --id $project_id --no-follow
    sleep "$sleep_duration"

    csv_row=$((csv_row + 1))
done
