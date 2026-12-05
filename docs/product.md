# Product scope

mgo aims to let a human and AI share a phone session through a local daemon. Device input must be injected at device level; AI must never steer the host pointer, type into a mirror window, or use desktop coordinates. The desktop mirror is observation and human-input surface only.

Phase 0 delivers protocol/state-machine prototypes with mock backend and read-only Android capability detection. It does not deliver real Android input, frame streaming, UI tree, or production mirror. No external real-account/message/data-changing action is in scope.
