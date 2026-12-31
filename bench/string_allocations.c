/* #807 GNU linker probe, NEVER linked into timed/production binaries.
 * Counts successful linked allocator calls (not libc's internal calls).
 * Scoped memcpy/memmove measures actual runtime concat copy traffic, not
 * a size-derived estimate. PtStr layout is deliberately not inspected.
 * A concat's text may fill a buffer a freed string left (the runtime keeps
 * those), so a copy counts into any live heap block, whenever allocated.
 */
#include <inttypes.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
static uint64_t objects, fused, heap, reallocs, concat_heap, concat_reallocs, copied;
static int fail_allocation;
__attribute__((constructor)) static void configure(void) {
    fail_allocation = getenv("PYTHRUST_807_FAIL_ALLOC") != NULL;
}
static _Thread_local int inside;
/* Every live heap block of the (single-threaded) probed program. */
struct block { void *ptr; size_t size; };
#define LIVE_MAX 4096
static struct block live[LIVE_MAX];
static size_t live_used;
/* The blocks one concat copied into, and how much. */
struct allocation { void *ptr; uint64_t copied; };
static _Thread_local struct allocation active[8];
static _Thread_local size_t used;
static uint64_t probe_overflow;
static void remember(void *p,size_t n) {
    if(!p) return;
    if(live_used == LIVE_MAX) { probe_overflow++; return; }
    live[live_used++] = (struct block){p,n};
}
static void forget(void *p) {
    for(size_t i=0;i<live_used;i++)
        if(live[i].ptr == p) { live[i]=live[--live_used]; return; }
}
static void copying(void *d,size_t n) {
    if(!inside) return;
    uintptr_t addr=(uintptr_t)d;
    void *into=NULL;
    for(size_t i=0;i<live_used && !into;i++) {
        uintptr_t base=(uintptr_t)live[i].ptr;
        if(addr>=base && addr-base<=live[i].size && n<=live[i].size-(addr-base)) into=live[i].ptr;
    }
    if(!into) return;
    for(size_t i=0;i<used;i++)
        if(active[i].ptr == into) { active[i].copied+=n; return; }
    if(used == 8) { probe_overflow++; return; }
    active[used++] = (struct allocation){into,n};
}
/* Whether live block `block` is the one `object` lies in: string objects
 * come several to a block (D336), so the object's is not its own. */
static int holds(void *block,void *object) {
    uintptr_t base=(uintptr_t)block, addr=(uintptr_t)object;
    for(size_t i=0;i<live_used;i++)
        if(live[i].ptr == block) return addr>=base && addr-base<live[i].size;
    return block == object;
}
static void finish(void *object) {
    /* Exclude stack traffic and the returned object's construction;
     * count actual copies into the separate text buffers. */
    for(size_t i=0;i<used;i++)
        if(!holds(active[i].ptr,object)) copied+=active[i].copied;
    used=0;
}
extern void *__real_malloc(size_t);
extern void *__real_calloc(size_t,size_t);
extern void *__real_realloc(void *,size_t);
extern void __real_free(void *);
extern void *__real_memcpy(void *,const void *,size_t);
extern void *__real_memmove(void *,const void *,size_t);
void *__wrap_malloc(size_t n) {
    if(inside && fail_allocation) return NULL;
    void *p=__real_malloc(n);
    if(p) { heap++; if(inside) concat_heap++; }
    remember(p,n);
    return p;
}
void *__wrap_calloc(size_t n,size_t s) {
    void *p=__real_calloc(n,s);
    if(p) { heap++; if(inside) concat_heap++; }
    remember(p,n*s);
    return p;
}
void *__wrap_realloc(void *p,size_t n) {
    void *r=__real_realloc(p,n);
    if(r) { reallocs++; if(inside) concat_reallocs++; forget(p); remember(r,n); }
    return r;
}
void __wrap_free(void *p) {
    forget(p);
    __real_free(p);
}
void *__wrap_memcpy(void *d,const void *s,size_t n) {
    copying(d,n);
    return __real_memcpy(d,s,n);
}
void *__wrap_memmove(void *d,const void *s,size_t n) {
    copying(d,n);
    return __real_memmove(d,s,n);
}
extern void *__real_pt_str_new(const unsigned char *,size_t);
void *__wrap_pt_str_new(const unsigned char *s,size_t n) {
    if(fail_allocation && n==5 && s[0]=='L' && s[1]=='A' && s[2]=='T' && s[3]=='E' && s[4]=='R') {
        static const char marker[]="LATER_OPERAND_EXECUTED\n";
        (void)write(2,marker,sizeof(marker)-1);
    }
    return __real_pt_str_new(s,n);
}
/* A literal is made by pt_static_str since D302: the marker follows it.
 * Weak so the same probe also links against an archive without it. */
extern void *__real_pt_static_str(void *,const unsigned char *,size_t) __attribute__((weak));
void *__wrap_pt_static_str(void *cell,const unsigned char *s,size_t n) {
    if(fail_allocation && n==5 && s[0]=='L' && s[1]=='A' && s[2]=='T' && s[3]=='E' && s[4]=='R') {
        static const char marker[]="LATER_OPERAND_EXECUTED\n";
        (void)write(2,marker,sizeof(marker)-1);
    }
    return __real_pt_static_str(cell,s,n);
}
extern void *__real_pt_str_concat(const void *,const void *);
void *__wrap_pt_str_concat(const void *a,const void *b) {
    inside++; void *p=__real_pt_str_concat(a,b); inside--; finish(p); objects++; return p;
}
/* Weak so the same probe also links against the pre-#807 archive. */
extern void *__real_pt_str_concat3(const void *,const void *,const void *) __attribute__((weak));
void *__wrap_pt_str_concat3(const void *a,const void *b,const void *c) {
    inside++; void *p=__real_pt_str_concat3(a,b,c); inside--; finish(p); objects++; fused++; return p;
}
/* A run of `+` joined in one allocation (D332): inside it an allocation
 * can be refused, and its copies are no concat's. Weak so the same probe
 * also links against an archive without it. */
extern void *__real_pt_str_chain(const void *,size_t,uint64_t) __attribute__((weak));
void *__wrap_pt_str_chain(const void *parts,size_t n,uint64_t ints) {
    inside++; void *p=__real_pt_str_chain(parts,n,ints); inside--; used=0; return p;
}
/* The string of an int that starts a run (D333): its object's allocation
 * can be refused, as a concat's can, and is no concat's. */
extern void *__real_pt_str_from_int(int64_t);
void *__wrap_pt_str_from_int(int64_t n) {
    inside++; void *p=__real_pt_str_from_int(n); inside--; used=0; return p;
}
__attribute__((destructor)) static void report(void) {
    fprintf(stderr,"concat_objects=%"PRIu64"\nfused_calls=%"PRIu64"\nheap_allocations=%"PRIu64"\nheap_reallocations=%"PRIu64"\nconcat_allocations=%"PRIu64"\nconcat_reallocations=%"PRIu64"\nconcat_copied_bytes=%"PRIu64"\nprobe_overflow=%"PRIu64"\n",
    objects,fused,heap,reallocs,concat_heap,concat_reallocs,copied,probe_overflow);
}
