UPDATE documents_category c SET position = n.position
  FROM (SELECT id, row_number() OVER (PARTITION BY parent_id ORDER BY name, id) - 1 AS position FROM documents_category) n WHERE n.id = c.id;
