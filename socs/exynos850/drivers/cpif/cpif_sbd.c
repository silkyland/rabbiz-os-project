// SPDX-License-Identifier: GPL-2.0
/*
 * A21s SBD v1 bootstrap, following vendor create_sbd_mem_map/init_sbd_link.
 * This publishes real buffer descriptors, not a working userspace data plane.
 */
#include <linux/io.h>
#include <linux/slab.h>
#include <linux/unaligned.h>

#include "cpif.h"

#define CPIF_SBD_DESC_OFF	0x800
#define CPIF_SBD_DATA_OFF	0x10000
#define CPIF_SBD_MAX_CHANNELS	32

struct cpif_sbd_rb_desc {
	__le16 ch;
	__le16 reserved;
	__le16 direction;
	__le16 signaling;
	__le32 sig_mask;
	__le16 length;
	__le16 id;
	__le16 buff_size;
	__le16 payload_offset;
} __packed;

struct cpif_sbd_rb_channel {
	__le32 rb_desc_offset;
	__le32 buff_pos_array_offset;
} __packed;

struct cpif_sbd_global_desc {
	__le32 version;
	__le32 num_channels;
	__le32 rpwp_array_offset;
	struct cpif_sbd_rb_channel channel[CPIF_SBD_MAX_CHANNELS][2];
	struct cpif_sbd_rb_desc rb[CPIF_SBD_MAX_CHANNELS][2];
} __packed;

static_assert(sizeof(struct cpif_sbd_rb_desc) == 20);
static_assert(sizeof(struct cpif_sbd_global_desc) == 1804);

/* Vendor a21s_eur_open_w00_r06 DT, in init_ctrl_tables() order.
 * PDP netdevs share the last two QoS rings; regional SKT/SPR rings are excluded.
 */
static const struct {
	u16 channel;
	u16 length[2];
	u16 size[2];
} cpif_sbd_channels[] = {
	{ 35,  { 16, 16 },    { 2048, 2048 } },
	{ 235, { 16, 32 },    { 4096, 4096 } },
	{ 236, { 16, 32 },    { 4096, 4096 } },
	{ 245, { 16, 512 },   { 2048, 2048 } },
	{ 1,   { 32, 64 },    { 2048, 2048 } },
	{ 25,  { 16, 16 },    { 2048, 2048 } },
	{ 28,  { 16, 128 },   { 2048, 2048 } },
	{ 244, { 16, 32 },    { 2048, 2048 } },
	{ 10,  { 256, 1024 }, { 2048, 2048 } },
	{ 11,  { 512, 1024 }, { 2048, 2048 } },
};

int cpif_sbd_bootstrap(struct cpif_dev *c)
{
	struct cpif_shmem_region *r = &c->shmem[CPIF_SHMEM_IPC];
	struct cpif_sbd_global_desc *g;
	u32 desc, data = CPIF_SBD_DATA_OFF;
	u8 *image;
	int id, dir, ret = 0;

	lockdep_assert_held(&c->lock);
	if (c->sbd_ready)
		return 0;
	if (!r->map || r->size < CPIF_SBD_DATA_OFF)
		return -ENODEV;
	image = kzalloc(CPIF_SBD_DATA_OFF, GFP_KERNEL);
	if (!image)
		return -ENOMEM;
	g = (void *)(image + CPIF_SBD_DESC_OFF);
	g->version = cpu_to_le32(1);
	g->num_channels = cpu_to_le32(ARRAY_SIZE(cpif_sbd_channels));
	desc = CPIF_SBD_DESC_OFF + sizeof(*g);
	g->rpwp_array_offset = cpu_to_le32(desc);
	/* Four u16 arrays: UL read/write, DL read/write. Initially all zero. */
	desc += 4 * sizeof(u16) * ARRAY_SIZE(cpif_sbd_channels);

	for (id = 0; id < ARRAY_SIZE(cpif_sbd_channels); id++) {
		for (dir = 0; dir < 2; dir++) {
			struct cpif_sbd_rb_desc *rb = &g->rb[id][dir];
			u32 len = cpif_sbd_channels[id].length[dir];
			u32 size = cpif_sbd_channels[id].size[dir];
			u32 slot;

			if (desc + 2 * len * sizeof(u32) > CPIF_SBD_DATA_OFF ||
			    data + len * size > r->size) {
				ret = -ENOSPC;
				goto out;
			}
			g->channel[id][dir].rb_desc_offset =
				cpu_to_le32((u8 *)rb - image);
			g->channel[id][dir].buff_pos_array_offset = cpu_to_le32(desc);
			rb->ch = cpu_to_le16(cpif_sbd_channels[id].channel);
			rb->direction = cpu_to_le16(dir);
			rb->signaling = cpu_to_le16(1);
			rb->sig_mask = cpu_to_le32(0x81);
			rb->length = cpu_to_le16(len);
			rb->id = cpu_to_le16(id);
			rb->buff_size = cpu_to_le16(size);
			for (slot = 0; slot < len; slot++)
				put_unaligned_le32(data + slot * size,
						   image + desc + slot * sizeof(u32));
			/* Buffer lengths follow buffer positions and remain zero. */
			desc += 2 * len * sizeof(u32);
			data += len * size;
		}
	}
	memcpy_toio(r->map + CPIF_SBD_DESC_OFF, image + CPIF_SBD_DESC_OFF,
		    CPIF_SBD_DATA_OFF - CPIF_SBD_DESC_OFF);
	/* Publish every descriptor and buffer position before PIF_INIT_DONE. */
	wmb();
	if (readl(r->map + CPIF_SBD_DESC_OFF) != 1 ||
	    readl(r->map + CPIF_SBD_DESC_OFF + 4) != ARRAY_SIZE(cpif_sbd_channels)) {
		ret = -EIO;
		goto out;
	}
	c->sbd_ready = true;
	dev_info(c->dev, "SBD v1: %zu channels, descriptors end 0x%x, buffers end 0x%x\n",
		 ARRAY_SIZE(cpif_sbd_channels), desc, data);
out:
	kfree(image);
	return ret;
}

#define CPIF_SBD_DIR_UL		0
#define CPIF_SBD_DIR_DL		1
#define CPIF_MASK_INT_VALID	0x0080
#define CPIF_MASK_SEND_DATA	0x0001

struct cpif_sbd_ring_info {
	void __iomem *base;
	size_t shmem_size;
	u32 num_channels;
	u32 rpwp_off;
	u32 pos_off;
	u16 length;
	u16 buff_size;
	u16 payload_offset;
};

static int cpif_sbd_get_ring(struct cpif_dev *c, u16 id, u16 dir,
			     struct cpif_sbd_ring_info *ri)
{
	struct cpif_shmem_region *r = &c->shmem[CPIF_SHMEM_IPC];
	void __iomem *g_io;
	u32 num_ch, rpwp_off, rb_off, pos_off;
	u16 len, bsz, poff;

	if (!c->sbd_ready || !r->map || r->size < CPIF_SBD_DATA_OFF)
		return -ENODEV;

	g_io = r->map + CPIF_SBD_DESC_OFF;
	num_ch = readl(g_io + offsetof(struct cpif_sbd_global_desc, num_channels));
	if (num_ch == 0 || num_ch > CPIF_SBD_MAX_CHANNELS || id >= num_ch || dir > 1)
		return -EINVAL;

	rpwp_off = readl(g_io + offsetof(struct cpif_sbd_global_desc, rpwp_array_offset));
	rb_off = readl(g_io + offsetof(struct cpif_sbd_global_desc, channel[0][0]) +
		       (id * 2 + dir) * sizeof(struct cpif_sbd_rb_channel) +
		       offsetof(struct cpif_sbd_rb_channel, rb_desc_offset));
	pos_off = readl(g_io + offsetof(struct cpif_sbd_global_desc, channel[0][0]) +
			(id * 2 + dir) * sizeof(struct cpif_sbd_rb_channel) +
			offsetof(struct cpif_sbd_rb_channel, buff_pos_array_offset));

	if (rpwp_off + 4 * sizeof(u16) * num_ch > r->size ||
	    rb_off + sizeof(struct cpif_sbd_rb_desc) > r->size)
		return -EIO;

	len = readw(r->map + rb_off + offsetof(struct cpif_sbd_rb_desc, length));
	bsz = readw(r->map + rb_off + offsetof(struct cpif_sbd_rb_desc, buff_size));
	poff = readw(r->map + rb_off + offsetof(struct cpif_sbd_rb_desc, payload_offset));

	if (!len || !bsz || poff >= bsz ||
	    pos_off + 2 * (u32)len * sizeof(u32) > r->size)
		return -EIO;

	ri->base = r->map;
	ri->shmem_size = r->size;
	ri->num_channels = num_ch;
	ri->rpwp_off = rpwp_off;
	ri->pos_off = pos_off;
	ri->length = len;
	ri->buff_size = bsz;
	ri->payload_offset = poff;
	return 0;
}

static inline void __iomem *cpif_sbd_rp_ptr(const struct cpif_sbd_ring_info *ri,
					    u16 id, u16 dir)
{
	/* rp[UL], wp[UL], rp[DL], wp[DL] */
	u32 arr_idx = (dir == CPIF_SBD_DIR_UL) ? 0 : 2;

	return ri->base + ri->rpwp_off +
	       (arr_idx * ri->num_channels + id) * sizeof(u16);
}

static inline void __iomem *cpif_sbd_wp_ptr(const struct cpif_sbd_ring_info *ri,
					    u16 id, u16 dir)
{
	u32 arr_idx = (dir == CPIF_SBD_DIR_UL) ? 1 : 3;

	return ri->base + ri->rpwp_off +
	       (arr_idx * ri->num_channels + id) * sizeof(u16);
}

bool cpif_sbd_rx_ready(struct cpif_dev *c, u16 id)
{
	struct cpif_sbd_ring_info ri;
	u16 rp, wp;

	if (cpif_sbd_get_ring(c, id, CPIF_SBD_DIR_DL, &ri))
		return false;

	rp = readw(cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_DL));
	wp = readw(cpif_sbd_wp_ptr(&ri, id, CPIF_SBD_DIR_DL));
	return rp != wp;
}

bool cpif_sbd_tx_ready(struct cpif_dev *c, u16 id)
{
	struct cpif_sbd_ring_info ri;
	u16 rp, wp, next;

	if (cpif_sbd_get_ring(c, id, CPIF_SBD_DIR_UL, &ri))
		return false;

	rp = readw(cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_UL));
	wp = readw(cpif_sbd_wp_ptr(&ri, id, CPIF_SBD_DIR_UL));
	next = (wp + 1) % ri.length;
	return next != rp;
}

ssize_t cpif_sbd_tx(struct cpif_dev *c, u16 id, const void *buf, size_t len)
{
	struct cpif_sbd_ring_info ri;
	u16 rp, wp, next;
	u32 pos;
	int ret;

	lockdep_assert_held(&c->lock);

	ret = cpif_sbd_get_ring(c, id, CPIF_SBD_DIR_UL, &ri);
	if (ret)
		return ret;

	if (len == 0 || len > (size_t)(ri.buff_size - ri.payload_offset))
		return -EMSGSIZE;

	rp = readw(cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_UL));
	wp = readw(cpif_sbd_wp_ptr(&ri, id, CPIF_SBD_DIR_UL));
	if (wp >= ri.length)
		return -EIO;
	next = (wp + 1) % ri.length;
	if (next == rp)
		return -EAGAIN;

	pos = readl(ri.base + ri.pos_off + wp * sizeof(u32));
	if ((size_t)pos + ri.payload_offset + len > ri.shmem_size)
		return -EIO;

	memcpy_toio(ri.base + pos + ri.payload_offset, buf, len);
	writel((u32)len, ri.base + ri.pos_off + (ri.length + wp) * sizeof(u32));
	wmb();
	writew(next, cpif_sbd_wp_ptr(&ri, id, CPIF_SBD_DIR_UL));
	wmb();

	cpif_mbox_set(c, CPIF_MBX_AP2CP_MSG,
		      CPIF_MASK_INT_VALID | CPIF_MASK_SEND_DATA);
	cpif_mbox_raise(c, CPIF_INT_AP2CP_MSG);
	return len;
}

ssize_t cpif_sbd_rx(struct cpif_dev *c, u16 id, void *buf, size_t max_len)
{
	struct cpif_sbd_ring_info ri;
	u16 rp, wp, next;
	u32 pos, frame_len;
	size_t copy_len;
	int ret;

	lockdep_assert_held(&c->lock);

	ret = cpif_sbd_get_ring(c, id, CPIF_SBD_DIR_DL, &ri);
	if (ret)
		return ret;

	rp = readw(cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_DL));
	wp = readw(cpif_sbd_wp_ptr(&ri, id, CPIF_SBD_DIR_DL));
	if (rp == wp)
		return -EAGAIN;
	if (rp >= ri.length)
		return -EIO;

	rmb();
	pos = readl(ri.base + ri.pos_off + rp * sizeof(u32));
	frame_len = readl(ri.base + ri.pos_off + (ri.length + rp) * sizeof(u32)) & 0xffff;
	if (frame_len > ri.buff_size - ri.payload_offset ||
	    (size_t)pos + ri.payload_offset + frame_len > ri.shmem_size) {
		/* Advance rp to avoid wedging the ring on a corrupt descriptor. */
		next = (rp + 1) % ri.length;
		writew(next, cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_DL));
		return -EIO;
	}

	copy_len = min_t(size_t, frame_len, max_len);
	if (copy_len > 0)
		memcpy_fromio(buf, ri.base + pos + ri.payload_offset, copy_len);

	next = (rp + 1) % ri.length;
	mb();
	writew(next, cpif_sbd_rp_ptr(&ri, id, CPIF_SBD_DIR_DL));
	return copy_len;
}
