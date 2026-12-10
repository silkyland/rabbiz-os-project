// SPDX-License-Identifier: GPL-2.0
/*
 * /dev/umts_ipc0, /dev/umts_ipc1, /dev/umts_rfs0 - SIPC data channel
 * stubs for the A21s cpif skeleton.
 *
 * Vendor implementation lives in link_device_memory*.c +
 * link_rx_pktproc.c + mcu_ipc.c: per-channel TX/RX ring buffers in
 * the "IPC" shmem region, doorbell interrupts through cp_mailbox
 * (0x11920000), and SIPC v5.0 frame formats from include/sipc5.h.
 *
 * This file only creates the device nodes so userspace (libsamsung-ipc)
 * can open them; every data op returns -EIO until the shmem queue +
 * mailbox engine is implemented.
 */
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/wait.h>

#include "cpif.h"

#define CPIF_IPC_DEV_NAMES	{ "umts_ipc0", "umts_ipc1" }
#define CPIF_RFS_DEV_NAME	"umts_rfs0"
#define CPIF_IPC_MAX_FRAME	4096

struct cpif_ipc_file {
	struct cpif_dev *c;
	u16 sbd_id;
	bool is_rfs;
};

static int cpif_ipc_open(struct inode *inode, struct file *filp)
{
	struct miscdevice *m = filp->private_data;
	struct cpif_dev *c = dev_get_drvdata(m->parent);
	struct cpif_ipc_file *f;

	if (!c)
		return -ENODEV;

	f = kzalloc(sizeof(*f), GFP_KERNEL);
	if (!f)
		return -ENOMEM;

	f->c = c;
	if (m == &c->rfs_dev) {
		f->sbd_id = CPIF_SBD_ID_RFS0;
		f->is_rfs = true;
		atomic_inc(&c->rfs_opened);
	} else if (m == &c->ipc_dev[1]) {
		f->sbd_id = CPIF_SBD_ID_IPC1;
		atomic_inc(&c->fmt_opened);
	} else {
		f->sbd_id = CPIF_SBD_ID_IPC0;
		atomic_inc(&c->fmt_opened);
	}

	filp->private_data = f;
	return 0;
}

static int cpif_ipc_release(struct inode *inode, struct file *filp)
{
	struct cpif_ipc_file *f = filp->private_data;

	if (f) {
		if (f->is_rfs)
			atomic_dec(&f->c->rfs_opened);
		else
			atomic_dec(&f->c->fmt_opened);
		kfree(f);
	}
	return 0;
}

bool cpif_rild_ready(struct cpif_dev *c)
{
	return atomic_read(&c->fmt_opened) > 0 &&
	       atomic_read(&c->rfs_opened) > 0;
}

static ssize_t cpif_ipc_read(struct file *filp, char __user *buf,
			     size_t count, loff_t *ppos)
{
	struct cpif_ipc_file *f = filp->private_data;
	struct cpif_dev *c = f->c;
	size_t max_len = min_t(size_t, count, CPIF_IPC_MAX_FRAME);
	u8 *kbuf;
	ssize_t ret;

	if (!c->sbd_ready)
		return -ENODEV;

	if (!cpif_sbd_rx_ready(c, f->sbd_id)) {
		if (filp->f_flags & O_NONBLOCK)
			return -EAGAIN;
		ret = wait_event_interruptible(c->wq,
				cpif_sbd_rx_ready(c, f->sbd_id) || !c->sbd_ready);
		if (ret)
			return ret;
		if (!c->sbd_ready)
			return -ENODEV;
	}

	kbuf = kmalloc(max_len, GFP_KERNEL);
	if (!kbuf)
		return -ENOMEM;

	mutex_lock(&c->lock);
	ret = cpif_sbd_rx(c, f->sbd_id, kbuf, max_len);
	mutex_unlock(&c->lock);

	if (ret > 0 && copy_to_user(buf, kbuf, ret))
		ret = -EFAULT;

	kfree(kbuf);
	return ret;
}

static ssize_t cpif_ipc_write(struct file *filp, const char __user *buf,
			      size_t count, loff_t *ppos)
{
	struct cpif_ipc_file *f = filp->private_data;
	struct cpif_dev *c = f->c;
	u8 *kbuf;
	ssize_t ret;

	if (!c->sbd_ready)
		return -ENODEV;
	if (count == 0 || count > CPIF_IPC_MAX_FRAME)
		return -EMSGSIZE;

	if (!cpif_sbd_tx_ready(c, f->sbd_id)) {
		if (filp->f_flags & O_NONBLOCK)
			return -EAGAIN;
		ret = wait_event_interruptible(c->wq,
				cpif_sbd_tx_ready(c, f->sbd_id) || !c->sbd_ready);
		if (ret)
			return ret;
		if (!c->sbd_ready)
			return -ENODEV;
	}

	kbuf = memdup_user(buf, count);
	if (IS_ERR(kbuf))
		return PTR_ERR(kbuf);

	mutex_lock(&c->lock);
	ret = cpif_sbd_tx(c, f->sbd_id, kbuf, count);
	mutex_unlock(&c->lock);

	kfree(kbuf);
	return ret;
}

static __poll_t cpif_ipc_poll(struct file *filp, poll_table *wait)
{
	struct cpif_ipc_file *f = filp->private_data;
	struct cpif_dev *c = f->c;
	__poll_t mask = 0;

	poll_wait(filp, &c->wq, wait);
	if (!c->sbd_ready)
		return EPOLLERR | EPOLLHUP;
	if (cpif_sbd_rx_ready(c, f->sbd_id))
		mask |= EPOLLIN | EPOLLRDNORM;
	if (cpif_sbd_tx_ready(c, f->sbd_id))
		mask |= EPOLLOUT | EPOLLWRNORM;
	return mask;
}

static long cpif_ipc_ioctl(struct file *filp, unsigned int cmd,
			   unsigned long arg)
{
	/* Vendor ioctls on ipc devices: link status, pdn/cid mgmt,
	 * flow control. TODO when userspace needs them. */
	return -ENOIOCTLCMD;
}

static const struct file_operations cpif_ipc_fops = {
	.owner		= THIS_MODULE,
	.open		= cpif_ipc_open,
	.release	= cpif_ipc_release,
	.read		= cpif_ipc_read,
	.write		= cpif_ipc_write,
	.poll		= cpif_ipc_poll,
	.unlocked_ioctl	= cpif_ipc_ioctl,
	.compat_ioctl	= cpif_ipc_ioctl,
	.llseek		= noop_llseek,
};

int cpif_ipc_register(struct cpif_dev *c)
{
	static const char * const names[2] = CPIF_IPC_DEV_NAMES;
	int i, ret;

	for (i = 0; i < 2; i++) {
		c->ipc_dev[i].minor = MISC_DYNAMIC_MINOR;
		c->ipc_dev[i].name = names[i];
		c->ipc_dev[i].fops = &cpif_ipc_fops;
		c->ipc_dev[i].parent = c->dev;

		ret = misc_register(&c->ipc_dev[i]);
		if (ret) {
			dev_err(c->dev, "register %s failed: %d\n",
				names[i], ret);
			while (--i >= 0)
				misc_deregister(&c->ipc_dev[i]);
			return ret;
		}
	}

	c->rfs_dev.minor = MISC_DYNAMIC_MINOR;
	c->rfs_dev.name = CPIF_RFS_DEV_NAME;
	c->rfs_dev.fops = &cpif_ipc_fops;
	c->rfs_dev.parent = c->dev;

	ret = misc_register(&c->rfs_dev);
	if (ret) {
		dev_err(c->dev, "register %s failed: %d\n",
			CPIF_RFS_DEV_NAME, ret);
		cpif_ipc_unregister(c);
	}
	return ret;
}

void cpif_ipc_unregister(struct cpif_dev *c)
{
	misc_deregister(&c->rfs_dev);
	misc_deregister(&c->ipc_dev[0]);
	misc_deregister(&c->ipc_dev[1]);
}
