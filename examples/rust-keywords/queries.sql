-- name: CreateItem :one
INSERT INTO items ("type", gen, "self", "_")
VALUES (?, ?, ?, ?)
RETURNING "type", gen, "self", "_";
