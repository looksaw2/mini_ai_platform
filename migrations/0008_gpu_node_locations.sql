ALTER TABLE nodes
    ADD COLUMN location_label TEXT,
    ADD COLUMN location_region TEXT,
    ADD COLUMN location_zone TEXT,
    ADD COLUMN latitude_microdegrees INTEGER,
    ADD COLUMN longitude_microdegrees INTEGER,
    ADD CONSTRAINT nodes_location_label_check
        CHECK (location_label IS NULL OR btrim(location_label) <> ''),
    ADD CONSTRAINT nodes_location_coordinates_pair_check
        CHECK ((latitude_microdegrees IS NULL) = (longitude_microdegrees IS NULL)),
    ADD CONSTRAINT nodes_location_latitude_check
        CHECK (latitude_microdegrees IS NULL OR latitude_microdegrees BETWEEN -90000000 AND 90000000),
    ADD CONSTRAINT nodes_location_longitude_check
        CHECK (longitude_microdegrees IS NULL OR longitude_microdegrees BETWEEN -180000000 AND 180000000),
    ADD CONSTRAINT nodes_location_label_required_check
        CHECK (latitude_microdegrees IS NULL OR location_label IS NOT NULL);
