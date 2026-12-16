/*
 * A pntOS transport plugin in C, for a Rust host (the reverse of harness.c).
 *
 * On start_listening it sends an ASPN position measurement to the mediator,
 * doing its own reference counting.
 */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <pntos.h>

/* ---- managed memory --------------------------------------------------- */

/*
 * The message, its reference count and everything the ASPN struct points to,
 * in a single allocation freed with one free().
 */
typedef struct OwnedMessage {
	PntosMessage message;      /* must be first: pntOS reads memory from it */
	PntosManagedMemory memory;
	size_t refcount;
	Aspn23MeasurementPosition aspn;
	double covariance[4];
	char source[64];
} OwnedMessage;

static void message_inc_ref(void* p)
{
	((OwnedMessage*) p)->refcount++;
}

static void message_dec_ref(void* p)
{
	OwnedMessage* owned = (OwnedMessage*) p;
	if (--owned->refcount == 0) {
		free(owned);
	}
}

static size_t message_num_refs(void* p)
{
	return ((OwnedMessage*) p)->refcount;
}

static PntosMessage* make_position(void)
{
	OwnedMessage* owned = calloc(1, sizeof(OwnedMessage));
	if (!owned) {
		return NULL;
	}

	owned->memory.inc_ref = message_inc_ref;
	owned->memory.dec_ref = message_dec_ref;
	owned->memory.num_refs = message_num_refs;
	owned->refcount = 1;

	owned->covariance[0] = 9.0;
	owned->covariance[3] = 16.0;

	owned->aspn.header.message_type = ASPN_MEASUREMENT_POSITION;
	owned->aspn.header.vendor_id = 0x43434343u;   /* "CCCC" */
	owned->aspn.header.device_id = 99;
	owned->aspn.header.context_id = 2;
	owned->aspn.header.sequence_id = 5;
	owned->aspn.time_of_validity.elapsed_nsec = 1234567890123456789LL;
	owned->aspn.reference_frame = ASPN23_MEASUREMENT_POSITION_REFERENCE_FRAME_GEODETIC;
	owned->aspn.term1 = 0.5;
	owned->aspn.term2 = -1.25;
	owned->aspn.term3 = 0.0 / 0.0;   /* missing, spelled NaN */
	owned->aspn.num_meas = 2;
	owned->aspn.covariance = owned->covariance;
	owned->aspn.error_model = ASPN23_MEASUREMENT_POSITION_ERROR_MODEL_NONE;
	owned->aspn.num_error_model_params = 0;
	owned->aspn.error_model_params = NULL;
	owned->aspn.num_integrity = 0;
	owned->aspn.integrity = NULL;

	strcpy(owned->source, "/c-plugin/position");

	owned->message.memory = &owned->memory;
	owned->message.wrapped_message = (AspnBase*) &owned->aspn;
	owned->message.source_identifier = owned->source;

	return &owned->message;
}

/* ---- the plugin ------------------------------------------------------- */

static PntosMediator* held_mediator = NULL;

static void plugin_inc_ref(void* p) { (void) p; }
static void plugin_dec_ref(void* p) { (void) p; }
static size_t plugin_num_refs(void* p) { (void) p; return 1; }

static PntosManagedMemory plugin_memory = {
    plugin_inc_ref, plugin_dec_ref, plugin_num_refs
};

static void plugin_init(struct PntosCommonPlugin* self, char* resources, PntosMediator* mediator)
{
	(void) self;
	held_mediator = mediator;
	if (mediator && mediator->log_message) {
		char line[256];
		snprintf(line, sizeof(line), "c-plugin initialised, resources=%s",
		         resources ? resources : "<none>");
		mediator->log_message(mediator, PNTOS_LOG_LEVEL_INFO, line);
	}

	/* And the printf version, with real varargs.
	 *
	 * No NULL check: log_message_fmt is non-nullable, and checking would
	 * hide a missing function. */
	mediator->log_message_fmt(mediator, PNTOS_LOG_LEVEL_WARN,
	                          "formatted: %s=%d %.2f %c%%", "n", 7, 1.5, 'x');
}

static void plugin_shutdown(struct PntosCommonPlugin* self)
{
	(void) self;
	if (held_mediator) {
		/* init_plugin handed us a reference; release it. */
		held_mediator->memory->dec_ref(held_mediator);
		held_mediator = NULL;
	}
}

static void plugin_start(struct PntosTransportPlugin* self)
{
	(void) self;

	if (held_mediator && held_mediator->process_pntos_message) {
		PntosMessage* message = make_position();
		if (message) {
			/* Returning a managed pointer hands over this reference. */
			held_mediator->process_pntos_message(held_mediator, message);
		}
	}
}

static void plugin_stop(struct PntosTransportPlugin* self)
{
	(void) self;
}

static void plugin_broadcast(struct PntosTransportPlugin* self, PntosMessage* message,
                             char* channel_name)
{
	(void) self;
	(void) channel_name;
	/* We were handed a reference; release it. */
	message->memory->dec_ref(message);
}

static char plugin_identifier[] = "c-transport0";

static PntosTransportPlugin transport = {
    {
        &plugin_memory,
        plugin_init,
        plugin_shutdown,
        PNTOS_TRANSPORT_PLUGIN,
        plugin_identifier,
    },
    plugin_start,
    plugin_stop,
    plugin_broadcast,
};

/* ---- the library entry point ------------------------------------------ */

static void array_inc_ref(void* p) { (void) p; }
static void array_dec_ref(void* p) { (void) p; }
static size_t array_num_refs(void* p) { (void) p; return 1; }

static PntosManagedMemory array_memory = {
    array_inc_ref, array_dec_ref, array_num_refs
};

static PntosCommonPlugin* plugin_list[] = { (PntosCommonPlugin*) &transport };

static PntosPluginArray plugin_array = { &array_memory, plugin_list, 1 };

static struct PntosPluginArray* load_plugins(void)
{
	return &plugin_array;
}

PntosPluginsDescription PNTOS_PLUGIN_MAGIC_SYMBOL = {
    PNTOS_LOADER_API_VERSION,
    PNTOS_PLUGIN_API_VERSION,
    load_plugins,
};
