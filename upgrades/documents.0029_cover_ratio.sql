UPDATE documents_document SET cover_crop = jsonb_build_object(
    'cx', (cover_crop->>'x')::int + (cover_crop->>'width')::int / 2,
    'cy', (cover_crop->>'y')::int + greatest(1, (cover_crop->>'width')::int * 3 / 4) / 2,
    'width', (cover_crop->>'width')::int) WHERE cover_crop->>'x' IS NOT NULL;
