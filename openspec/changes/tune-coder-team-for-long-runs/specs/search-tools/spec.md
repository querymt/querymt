# Spec Delta

## Purpose

Defines which directories the built-in search tools `search_text` and `glob` accept as the place to search.

## ADDED Requirements

### Requirement: Search tools refuse the filesystem root
`search_text` and `glob` SHALL fail a call whose `path` resolves to the filesystem root, with an error that tells the caller to omit `path` or name a narrower directory. They SHALL accept it when the session's working directory is itself the root. They SHALL accept any other directory, including the user's home directory.

#### Scenario: Search from the root is refused
- **WHEN** `search_text` or `glob` is called with `path` `/` in a session whose working directory is a project
- **THEN** the call fails without searching, and the error tells the caller to use the working directory or a narrower one

#### Scenario: Search from the home directory runs
- **WHEN** `search_text` is called with `path` `~`
- **THEN** the path is accepted

#### Scenario: Working directory is the root
- **WHEN** the session's working directory is `/` and `glob` is called with `path` `/`
- **THEN** the path is accepted
