# This tree's server in the image of the release before, for live.sh: `cargo build --profile iterate`
# on Alpine has put it under target/.
ARG BASE
FROM ${BASE}
COPY target/iterate/sealskin crates/sealskin/assets/template_schema.yml /app/sealskin/
RUN printf '#!/usr/bin/with-contenv bash\nexec s6-setuidgid abc /app/sealskin/sealskin\n' > /etc/s6-overlay/s6-rc.d/svc-sealskin/run
