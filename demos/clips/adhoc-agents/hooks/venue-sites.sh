#!/bin/sh
# Let the browser open the three venue sites, and nothing else.
host=$(jq -r '.tool_input.url' | sed -E 's#^[a-z]+://([^/:?]+).*#\1#')
case "$host" in
  quintadovale.example|armazem16.example|casadaribeira.example)
    printf '{}' ;;
  *)
    printf '{"decision":"block","reason":"Not one of the venue sites"}' ;;
esac
